//! Certificates: what a TLS Secret's `tls.crt` shows, and whether it covers a host.
//!
//! Only the public certificate is read. Keys and every other field of a Secret are never
//! touched, and the summary holds derived fields only (names, dates, issuer, fingerprint).

use kubyl_kubeconfig_core::certs::{CertInfo, pem_blocks, pem_from_data};
use serde_json::Value;

use crate::inputs::CertLookup;
use crate::model::CertSummary;

/// What `tls.crt` of a Secret (a full object, with `data`) shows.
pub fn lookup(secret: &Value) -> CertLookup {
    // Metadata-only objects have no type; a full Secret has one.
    if let Some(ty) = secret
        .pointer("/type")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty() && *t != "kubernetes.io/tls")
    {
        return CertLookup::WrongType(ty.to_string());
    }
    let Some(data) = secret
        .pointer("/data/tls.crt")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())
    else {
        return CertLookup::NoCertificate;
    };
    match pem_from_data(data) {
        Ok(pem) => summarize_pem(&pem),
        Err(e) => CertLookup::Invalid(e),
    }
}

/// What the first certificate of a PEM text shows (the leaf of a chain). Only certificate
/// blocks are looked at; a key in the same text is never parsed.
pub fn summarize_pem(pem: &str) -> CertLookup {
    let Some(block) = pem_blocks(pem)
        .into_iter()
        .find(|b| b.label == "CERTIFICATE")
    else {
        return CertLookup::Invalid("no certificate in the PEM text".into());
    };
    match CertInfo::parse(&block.der) {
        Ok(info) => CertLookup::Found(CertSummary {
            subject: info.common_name(),
            issuer: issuer_name(&info),
            names: info.names.clone(),
            not_before: info.not_before.as_second(),
            not_after: info.not_after.as_second(),
            fingerprint: info.fingerprint(),
        }),
        Err(e) => CertLookup::Invalid(e),
    }
}

fn issuer_name(info: &CertInfo) -> String {
    // The issuer's CN, as the subject's is shown.
    for part in info.issuer.split(',') {
        if let Some(cn) = part.trim().strip_prefix("CN=") {
            return cn.to_string();
        }
    }
    info.issuer.clone()
}

/// Whether a certificate name covers a host: exactly, or a wildcard for one label
/// (`*.example.com` covers `a.example.com`, not `a.b.example.com` and not `example.com`).
pub fn covers(name: &str, host: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    if name == host {
        return true;
    }
    if let Some(suffix) = name.strip_prefix("*.")
        && let Some(rest) = host.strip_suffix(&format!(".{suffix}"))
    {
        return !rest.is_empty() && !rest.contains('.') && rest != "*";
    }
    false
}

/// The hosts that no name of the certificate covers.
pub fn uncovered<'a>(names: &[String], hosts: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    hosts
        .into_iter()
        .filter(|h| !h.is_empty() && h.as_str() != "*")
        .filter(|h| !names.iter().any(|n| covers(n, h)))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_cover_one_label() {
        assert!(covers("example.com", "EXAMPLE.com"));
        assert!(covers("*.example.com", "shop.example.com"));
        assert!(!covers("*.example.com", "a.shop.example.com"));
        assert!(!covers("*.example.com", "example.com"));
        assert!(covers("*.example.com", "*.example.com"));
        assert!(!covers("shop.example.com", "*.example.com"));
    }

    #[test]
    fn a_secret_without_a_certificate() {
        let secret = serde_json::json!({"data": {"tls.key": "c2VjcmV0"}});
        assert_eq!(lookup(&secret), CertLookup::NoCertificate);
        let broken = serde_json::json!({"data": {"tls.crt": "bm9wZQ=="}});
        assert!(matches!(lookup(&broken), CertLookup::Invalid(_)));
    }
}
