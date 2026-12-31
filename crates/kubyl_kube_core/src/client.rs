//! Building a `kube::Client` for a context and checking that it can talk to the cluster.

use std::sync::Arc;
use std::time::{Duration, Instant};

use http::Uri;
use k8s_openapi::api::authentication::v1::SelfSubjectReview;
use kube::config::{AuthInfo, ExecAuthCluster, KubeConfigOptions, Kubeconfig};
use kube::{Api, Client, Config};
use secrecy::{ExposeSecret as _, SecretString};
use tower::buffer::BufferLayer;
use tower::filter::AsyncFilterLayer;

use crate::auth::oidc::{OidcParams, OidcSecrets};
use crate::auth::openshift::OpenShiftParams;
use crate::auth::store::Credentials;
use crate::auth::{
    AuthError, AuthLayer, AuthMethod, BearerToken, CredentialSource, ExecAuth, OidcAuth,
    OpenShiftAuth, exec,
};
use crate::kubeconfig::ContextInfo;
use crate::transport::{self, ConnectionCounts};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Requests queued in front of the auth layer.
const BUFFER_SIZE: usize = 1024;

/// Why connecting failed. Messages never contain credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectError {
    /// OIDC needs an interactive sign-in.
    SignInRequired,
    /// Credentials were rejected or couldn't be obtained. `detail` is exec plugin stderr.
    Auth {
        message: String,
        detail: Option<String>,
    },
    /// The user cancelled the sign-in of an exec plugin.
    Cancelled,
    /// Authenticated, but not allowed to do even basic reads.
    Forbidden(String),
    /// Network, TLS or server errors.
    Unreachable(String),
    /// The kubeconfig entry is unusable.
    Config(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::SignInRequired => f.write_str("sign-in required"),
            ConnectError::Auth { message, .. } => write!(f, "authentication failed: {message}"),
            ConnectError::Cancelled => f.write_str("the sign-in was cancelled"),
            ConnectError::Forbidden(message) => write!(f, "forbidden: {message}"),
            ConnectError::Unreachable(message) => f.write_str(message),
            ConnectError::Config(message) => write!(f, "invalid kubeconfig: {message}"),
        }
    }
}

impl ConnectError {
    /// Classifies a kube error.
    pub fn from_kube(err: &kube::Error) -> Self {
        if let Some(auth) = AuthError::find(err) {
            return match auth {
                AuthError::SignInRequired => ConnectError::SignInRequired,
                AuthError::Cancelled => ConnectError::Cancelled,
                AuthError::Exec { message, stderr } => ConnectError::Auth {
                    message: message.clone(),
                    detail: stderr.clone(),
                },
                AuthError::Failed(message) => ConnectError::Auth {
                    message: message.clone(),
                    detail: None,
                },
            };
        }
        match err {
            kube::Error::Api(status) if status.code == 401 => ConnectError::Auth {
                message: "the API server rejected the credentials (401 Unauthorized)".into(),
                detail: None,
            },
            kube::Error::Api(status) if status.code == 403 => {
                ConnectError::Forbidden(status.message.clone())
            }
            kube::Error::Api(status) => {
                ConnectError::Unreachable(format!("{} ({})", status.message, status.code))
            }
            other => ConnectError::Unreachable(error_chain(other)),
        }
    }
}

/// `error: source: source…`, deduplicated.
pub fn error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut message = err.to_string();
    let mut source = err.source();
    while let Some(err) = source {
        let next = err.to_string();
        if !message.contains(&next) {
            message.push_str(": ");
            message.push_str(&next);
        }
        source = err.source();
    }
    message
}

/// A client plus what Kubyl manages for it.
#[derive(Clone)]
pub struct BuiltClient {
    pub client: Client,
    pub credentials: Option<CredentialSource>,
    /// The user's bearer token, when they authenticate with one (not client certificates).
    pub bearer: Option<BearerToken>,
    pub default_namespace: String,
    /// The proxy in use (kubeconfig `proxy-url` or `HTTPS_PROXY`).
    pub proxy: Option<String>,
    /// A client certificate from an exec plugin expires then; the client must be rebuilt.
    pub rebuild_at: Option<jiff::Timestamp>,
    /// Its open connections to the API server.
    pub connections: Arc<ConnectionCounts>,
}

/// Builds a client for `info` from its parsed kubeconfig. Runs exec plugins that return
/// client certificates (they're needed for the TLS setup); token plugins run lazily. `by_user`:
/// the user asked for this connection, so a sign-in they cancelled before may ask again.
pub async fn build(
    info: &ContextInfo,
    kubeconfig: Arc<Kubeconfig>,
    store: &Credentials,
    by_user: bool,
) -> Result<BuiltClient, ConnectError> {
    let options = KubeConfigOptions {
        context: Some(info.context.clone()),
        ..Default::default()
    };
    let mut config = Config::from_custom_kubeconfig((*kubeconfig).clone(), &options)
        .await
        .map_err(|err| ConnectError::Config(error_chain(&err)))?;
    config.connect_timeout = Some(CONNECT_TIMEOUT);
    if config.proxy_url.is_none() {
        config.proxy_url = env_proxy(&config.cluster_url);
    }

    let mut credentials = None;
    let mut rebuild_at = None;
    match &info.auth {
        AuthMethod::Oidc(params) => {
            let secrets = oidc_secrets(&config.auth_info, store);
            let params = OidcParams {
                credentials: store.clone(),
                ..params.clone()
            };
            credentials = Some(CredentialSource::Oidc(Arc::new(OidcAuth::new(
                params, secrets,
            ))));
            strip_managed_auth(&mut config.auth_info);
        }
        AuthMethod::OpenShift => {
            // The kubeconfig token is only the first one to try; see `auth::openshift`.
            let token = config
                .auth_info
                .token
                .take()
                .filter(|_| store.uses_kubeconfig_tokens());
            credentials = Some(CredentialSource::OpenShift(OpenShiftAuth::shared(
                OpenShiftParams {
                    server: info
                        .server
                        .clone()
                        .unwrap_or_else(|| config.cluster_url.to_string()),
                    user: info.user.clone().unwrap_or_default(),
                    roots: config.root_cert.clone().unwrap_or_default(),
                    insecure: config.accept_invalid_certs,
                    proxy: config.proxy_url.as_ref().map(|u| u.to_string()),
                    credentials: store.clone(),
                },
                token,
            )));
        }
        AuthMethod::Exec(_) => {
            let exec_config = config
                .auth_info
                .exec
                .clone()
                .expect("exec auth has an exec config");
            let cluster = kubeconfig
                .clusters
                .iter()
                .find(|c| c.name == info.cluster)
                .and_then(|c| c.cluster.as_ref())
                .and_then(|c| ExecAuthCluster::try_from(c).ok());
            let auth = Arc::new(ExecAuth::new(info.name.clone(), exec_config, cluster));
            if by_user {
                auth.retry();
            }
            match auth.credential().await {
                Ok(exec::Credential::ClientCertificate { certificate, key }) => {
                    set_client_certificate(&mut config.auth_info, &certificate, &key);
                    rebuild_at = auth.expires_at().await;
                }
                Ok(exec::Credential::Token(_)) => {
                    credentials = Some(CredentialSource::Exec(auth));
                }
                Err(err) => return Err(ConnectError::from_auth(err)),
            }
            config.auth_info.exec = None;
        }
        _ => {}
    }

    let bearer = match (
        &credentials,
        &config.auth_info.token,
        &config.auth_info.token_file,
    ) {
        (Some(source), _, _) => Some(BearerToken::Managed(source.clone())),
        (None, Some(token), _) => Some(BearerToken::Static(token.clone())),
        (None, None, Some(file)) => Some(BearerToken::File(file.into())),
        _ => None,
    };

    let proxy = config
        .proxy_url
        .as_ref()
        .map(|u| redact_userinfo(&u.to_string()));
    let default_namespace = config.default_namespace.clone();

    let connections = Arc::new(ConnectionCounts::default());
    let builder = transport::client_builder(&config, connections.clone())
        .map_err(|err| ConnectError::Config(error_chain(&*err)))?;
    let client = match &credentials {
        // `AsyncFilter` clones its inner service per request; the boxed stack isn't `Clone`,
        // so a buffer (a channel to a worker task on the Tokio runtime) sits in between.
        Some(source) => builder
            .with_layer(&BufferLayer::new(BUFFER_SIZE))
            .with_layer(&AsyncFilterLayer::new(AuthLayer(source.clone())))
            .build(),
        None => builder.build(),
    };
    Ok(BuiltClient {
        client,
        credentials,
        bearer,
        default_namespace,
        proxy,
        rebuild_at,
        connections,
    })
}

/// Puts a plugin's PEM client certificate and key into `user`. An ExecCredential carries PEM text,
/// but kube's `*_data` fields hold it base64-encoded, as in a kubeconfig.
fn set_client_certificate(user: &mut AuthInfo, certificate: &str, key: &SecretString) {
    use base64::Engine as _;
    let encode = |pem: &str| base64::engine::general_purpose::STANDARD.encode(pem);
    user.client_certificate_data = Some(encode(certificate));
    user.client_key_data = Some(SecretString::from(encode(key.expose_secret())));
}

impl ConnectError {
    fn from_auth(err: AuthError) -> Self {
        match err {
            AuthError::SignInRequired => ConnectError::SignInRequired,
            AuthError::Cancelled => ConnectError::Cancelled,
            AuthError::Exec { message, stderr } => ConnectError::Auth {
                message,
                detail: stderr,
            },
            AuthError::Failed(message) => ConnectError::Auth {
                message,
                detail: None,
            },
        }
    }
}

fn oidc_secrets(user: &AuthInfo, store: &Credentials) -> OidcSecrets {
    let secrets = match (&user.auth_provider, &user.exec) {
        (Some(provider), _) => OidcSecrets::from_auth_provider(&provider.config),
        (None, Some(exec)) => OidcSecrets::from_kubelogin(exec),
        _ => OidcSecrets::default(),
    };
    if store.uses_kubeconfig_tokens() {
        secrets
    } else {
        secrets.without_tokens()
    }
}

/// The OIDC credentials of an OIDC context, straight from its kubeconfig (for signing in before
/// a client exists).
pub fn oidc_auth(
    info: &ContextInfo,
    kubeconfig: &Kubeconfig,
    store: &Credentials,
) -> Option<OidcAuth> {
    let AuthMethod::Oidc(params) = &info.auth else {
        return None;
    };
    let user = kubeconfig
        .auth_infos
        .iter()
        .find(|u| Some(&u.name) == info.user.as_ref())?
        .auth_info
        .as_ref()?;
    let params = OidcParams {
        credentials: store.clone(),
        ..params.clone()
    };
    Some(OidcAuth::new(params, oidc_secrets(user, store)))
}

/// Removes the credentials Kubyl provides itself, so kube doesn't run plugins or refresh OIDC.
fn strip_managed_auth(auth: &mut AuthInfo) {
    auth.exec = None;
    auth.auth_provider = None;
}

/// `HTTPS_PROXY`/`HTTP_PROXY` unless the host matches `NO_PROXY`.
pub fn env_proxy(cluster_url: &Uri) -> Option<Uri> {
    let var = |names: &[&str]| {
        names
            .iter()
            .find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))
    };
    let proxy = if cluster_url.scheme_str() == Some("http") {
        var(&["HTTP_PROXY", "http_proxy"])
    } else {
        var(&["HTTPS_PROXY", "https_proxy"])
    }?;
    let host = cluster_url.host()?;
    if no_proxy_matches(&var(&["NO_PROXY", "no_proxy"]).unwrap_or_default(), host) {
        return None;
    }
    // A bare `host:port` means HTTP.
    let proxy = if proxy.contains("://") {
        proxy
    } else {
        format!("http://{proxy}")
    };
    proxy.parse().ok()
}

/// `NO_PROXY` matching: `*`, exact hosts, domain suffixes (`.example.com` or `example.com`)
/// and IPv4 CIDRs.
fn no_proxy_matches(no_proxy: &str, host: &str) -> bool {
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_lowercase();
    no_proxy
        .split(',')
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
        .any(|entry| {
            if entry == "*" || entry == host {
                return true;
            }
            if let Some((net, bits)) = entry.split_once('/')
                && let (Ok(net), Ok(bits), Ok(ip)) = (
                    net.parse::<std::net::Ipv4Addr>(),
                    bits.parse::<u32>(),
                    host.parse::<std::net::Ipv4Addr>(),
                )
                && bits <= 32
            {
                let mask = if bits == 0 {
                    0
                } else {
                    u32::MAX << (32 - bits)
                };
                return u32::from(net) & mask == u32::from(ip) & mask;
            }
            let suffix = entry.trim_start_matches('.');
            host.ends_with(&format!(".{suffix}"))
        })
}

/// A proxy URL without its credentials (`http://***@proxy:3128`).
pub fn redact_userinfo(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => match rest.split_once('@') {
            Some((_, host)) => format!("{scheme}://***@{host}"),
            None => url.to_string(),
        },
        None => url.to_string(),
    }
}

/// What a successful connection check found.
#[derive(Clone, Debug)]
pub struct Probe {
    pub latency: Duration,
    pub version: k8s_openapi::apimachinery::pkg::version::Info,
    /// The authenticated user (SelfSubjectReview, Kubernetes 1.28+).
    pub user: Option<String>,
}

/// `GET /version` for latency and version, then a SelfSubjectReview to check the credentials
/// (`/version` is readable anonymously on most clusters).
pub async fn probe(client: &Client) -> Result<Probe, ConnectError> {
    let started = Instant::now();
    let version = client
        .apiserver_version()
        .await
        .map_err(|err| ConnectError::from_kube(&err))?;
    let latency = started.elapsed();
    let reviews: Api<SelfSubjectReview> = Api::all(client.clone());
    let user = match reviews
        .create(&Default::default(), &SelfSubjectReview::default())
        .await
    {
        Ok(review) => review
            .status
            .and_then(|s| s.user_info)
            .and_then(|u| u.username),
        // Older servers don't serve SelfSubjectReview; `/version` has to do.
        Err(kube::Error::Api(status)) if status.code == 404 => None,
        Err(err) => return Err(ConnectError::from_kube(&err)),
    };
    Ok(Probe {
        latency,
        version,
        user,
    })
}

/// A health ping: `GET /version` round trip. Also exercises the credentials.
pub async fn ping(client: &Client) -> Result<Duration, ConnectError> {
    let started = Instant::now();
    client
        .apiserver_version()
        .await
        .map_err(|err| ConnectError::from_kube(&err))?;
    Ok(started.elapsed())
}

#[cfg(test)]
mod tests {
    use super::*;

    // A throwaway self-signed P-256 certificate and its PKCS#8 key (CN=kubyl-test).
    const TEST_CERT: &str = "-----BEGIN CERTIFICATE-----
MIIBgTCCASegAwIBAgIUYH63n18wRp5wLVv1QPeE1/MqDY4wCgYIKoZIzj0EAwIw
FTETMBEGA1UEAwwKa3VieWwtdGVzdDAgFw0yNjEwMDQxODEzMzFaGA8yMTI2MDkx
MDE4MTMzMVowFTETMBEGA1UEAwwKa3VieWwtdGVzdDBZMBMGByqGSM49AgEGCCqG
SM49AwEHA0IABA8LmHVxErfKVa0RqciGOBMac5XXlrZneU/FAoY+jVIqszBIUuSl
A4LtVg4Xjv9zWPs+FiXfoYfTsnfPI2Pr05CjUzBRMB0GA1UdDgQWBBRwRpRjMm5u
DG/zwfREdruIrrBzzjAfBgNVHSMEGDAWgBRwRpRjMm5uDG/zwfREdruIrrBzzjAP
BgNVHRMBAf8EBTADAQH/MAoGCCqGSM49BAMCA0gAMEUCIQDfAP5c7OQzjQtmxJ0D
FVSemIBvlY2Apv/umeSyYthq3wIgCaIl7UgcsYc7/1/uQfxek4n7wLDyesRmRjLa
9OsnoXY=
-----END CERTIFICATE-----
";
    const TEST_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgSIxI7j7EboI78ORo
g7QDJ/1BvzPiuJ0tG3DdBz0ReLKhRANCAAQPC5h1cRK3ylWtEanIhjgTGnOV15a2
Z3lPxQKGPo1SKrMwSFLkpQOC7VYOF47/c1j7PhYl36GH07J3zyNj69OQ
-----END PRIVATE KEY-----
";

    #[test]
    fn exec_client_certificate_is_base64_encoded_for_kube() {
        use base64::Engine as _;
        let decode = |data: &str| {
            String::from_utf8(
                base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .unwrap(),
            )
            .unwrap()
        };
        let mut user = AuthInfo::default();
        set_client_certificate(&mut user, TEST_CERT, &SecretString::from(TEST_KEY));
        assert_eq!(decode(&user.client_certificate_data.unwrap()), TEST_CERT);
        assert_eq!(
            decode(user.client_key_data.unwrap().expose_secret()),
            TEST_KEY
        );
    }

    #[test]
    fn kube_reads_the_exec_client_certificate() {
        use kube::client::ConfigExt as _;
        // kube decodes the identity when it builds the TLS connector.
        let mut config = Config::new("https://127.0.0.1:6443".parse().unwrap());
        set_client_certificate(
            &mut config.auth_info,
            TEST_CERT,
            &SecretString::from(TEST_KEY),
        );
        config
            .rustls_https_connector()
            .expect("kube accepts the encoded certificate");
    }

    #[test]
    fn no_proxy_rules() {
        let rules = "localhost, .internal ,example.com,10.0.0.0/8";
        assert!(no_proxy_matches(rules, "localhost"));
        assert!(no_proxy_matches(rules, "k8s.platform.internal"));
        assert!(no_proxy_matches(rules, "api.example.com"));
        assert!(no_proxy_matches(rules, "example.com"));
        assert!(no_proxy_matches(rules, "10.2.3.4"));
        assert!(!no_proxy_matches(rules, "11.2.3.4"));
        assert!(!no_proxy_matches(rules, "notexample.com"));
        assert!(no_proxy_matches("*", "anything"));
        assert!(!no_proxy_matches("", "anything"));
    }

    #[test]
    fn redacts_proxy_credentials() {
        assert_eq!(
            redact_userinfo("http://u:p@proxy:3128"),
            "http://***@proxy:3128"
        );
        assert_eq!(redact_userinfo("http://proxy:3128"), "http://proxy:3128");
    }

    #[test]
    fn classifies_errors() {
        let status = |code| {
            kube::Error::Api(
                kube::core::Status::failure("nope", "Reason")
                    .with_code(code)
                    .boxed(),
            )
        };
        assert!(matches!(
            ConnectError::from_kube(&status(401)),
            ConnectError::Auth { .. }
        ));
        assert!(matches!(
            ConnectError::from_kube(&status(403)),
            ConnectError::Forbidden(_)
        ));
        assert!(matches!(
            ConnectError::from_kube(&status(500)),
            ConnectError::Unreachable(_)
        ));
        let auth = kube::Error::Service(Box::new(AuthError::SignInRequired));
        assert_eq!(ConnectError::from_kube(&auth), ConnectError::SignInRequired);
    }

    /// A kubeconfig that carries its author's OIDC tokens: a default handle may use them, a
    /// scoped one has to sign in itself.
    #[tokio::test]
    async fn scoped_handles_ignore_tokens_in_the_kubeconfig() {
        use base64::Engine as _;
        let exp = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"exp":4102444800}"#);
        let jwt = format!("e30.{exp}.sig");
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config");
        let yaml = crate::kubeconfig::fixtures::OTHER.replace(
            "client-id: kubernetes",
            &format!("client-id: kubernetes\n          id-token: {jwt}\n          refresh-token: author-refresh"),
        );
        assert_ne!(yaml, crate::kubeconfig::fixtures::OTHER);
        std::fs::write(&file, yaml).unwrap();
        let specs = crate::kubeconfig::source_specs(
            &crate::settings::KubeSettings {
                load_default_kubeconfig: false,
                kubeconfigs: vec![file.display().to_string()],
                ..Default::default()
            },
            None,
            None,
            &dir.path().join("pasted"),
        );
        let loaded = crate::kubeconfig::load(&specs);
        let info = loaded.contexts.iter().find(|c| c.auth.is_oidc()).unwrap();
        let config = &loaded.configs[&info.file];

        // SAFETY: tests in this crate don't read the variable concurrently with this write.
        unsafe { std::env::set_var("KUBYL_CREDENTIAL_STORE", "memory") };
        let own = oidc_auth(info, config, &Credentials::default()).unwrap();
        assert_eq!(own.token().await.ok().unwrap().expose_secret(), jwt);
        let other = oidc_auth(info, config, &Credentials::scoped("device/1")).unwrap();
        assert!(matches!(
            other.token().await,
            Err(AuthError::SignInRequired)
        ));

        // An `oc login` token in the kubeconfig is the same: the default handle tries it first.
        let oc = dir.path().join("oc");
        std::fs::write(
            &oc,
            "apiVersion: v1\nkind: Config\nclusters:\n- name: c\n  cluster: {server: \"https://api.oc.example.com:6443\", insecure-skip-tls-verify: true}\ncontexts:\n- name: oc\n  context: {cluster: c, user: u}\nusers:\n- name: u\n  user: {token: sha256~author}\ncurrent-context: oc\n",
        )
        .unwrap();
        let loaded = crate::kubeconfig::load(&crate::kubeconfig::source_specs(
            &crate::settings::KubeSettings {
                load_default_kubeconfig: false,
                kubeconfigs: vec![oc.display().to_string()],
                ..Default::default()
            },
            None,
            None,
            &dir.path().join("pasted"),
        ));
        let info = &loaded.contexts[0];
        assert_eq!(info.auth, AuthMethod::OpenShift);
        // Through `build`, which also wires `oidc_secrets` in for the OIDC contexts.
        let token = |store: Credentials| {
            let config = loaded.configs[&info.file].clone();
            async move {
                match build(info, config, &store, true)
                    .await
                    .ok()
                    .unwrap()
                    .credentials
                {
                    Some(CredentialSource::OpenShift(auth)) => auth.token().await,
                    _ => panic!("not an OpenShift context"),
                }
            }
        };
        assert_eq!(
            token(Credentials::default())
                .await
                .ok()
                .unwrap()
                .expose_secret(),
            "sha256~author"
        );
        assert!(matches!(
            token(Credentials::scoped("device/1")).await,
            Err(AuthError::SignInRequired)
        ));
    }

    #[tokio::test]
    async fn builds_clients_for_static_and_oidc_contexts() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config");
        // A fake client certificate can't be loaded into rustls; use a token here.
        let dev = crate::kubeconfig::fixtures::DEV.replace(
            "client-certificate-data: Zm9v\n      client-key-data: Zm9v",
            "token: abc",
        );
        assert_ne!(dev, crate::kubeconfig::fixtures::DEV);
        std::fs::write(&file, dev).unwrap();
        std::fs::write(dir.path().join("other"), crate::kubeconfig::fixtures::OTHER).unwrap();
        let specs = crate::kubeconfig::source_specs(
            &crate::settings::KubeSettings {
                load_default_kubeconfig: false,
                kubeconfigs: vec![
                    file.display().to_string(),
                    dir.path().join("other").display().to_string(),
                ],
                ..Default::default()
            },
            None,
            None,
            &dir.path().join("pasted"),
        );
        let loaded = crate::kubeconfig::load(&specs);
        let dev = &loaded.contexts[0];
        let built = build(
            dev,
            loaded.configs[&dev.file].clone(),
            &Credentials::default(),
            true,
        )
        .await
        .ok()
        .unwrap();
        assert!(built.credentials.is_none());
        assert_eq!(built.default_namespace, "payments");

        let oidc = loaded.contexts.iter().find(|c| c.auth.is_oidc()).unwrap();
        let built = build(
            oidc,
            loaded.configs[&oidc.file].clone(),
            &Credentials::default(),
            true,
        )
        .await
        .ok()
        .unwrap();
        assert!(matches!(built.credentials, Some(CredentialSource::Oidc(_))));
    }
}
