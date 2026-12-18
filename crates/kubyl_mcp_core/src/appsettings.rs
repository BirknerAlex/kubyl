//! Kubyl's own settings for agents: `get_settings` and `set_setting`.
//!
//! Which settings an agent may see and change is decided here, by default **no**: a setting is
//! offered only when it is a toggle, a number or a fixed choice (never free text, so nothing can
//! carry a path, a URL, a command or a credential) and its section is not one that guards or
//! reaches outside Kubyl ([`DENIED_SECTIONS`]: the MCP server and the agents themselves, Helm,
//! kubeconfigs, terminals, updates…). A change shows the old and the new value and needs the
//! writes switch and the user's approval, like every change.

use std::sync::Arc;

use futures::channel::{mpsc, oneshot};
use futures::future::BoxFuture;
use kubyl_settings_core::catalog::{Control, Item, Page};
use serde_json::{Value, json};

use crate::approval::ChangeDoc;
use crate::changes::{Action, Checked, Job, proposal};
use crate::tools::{ToolContext, required};

pub const READ_NAMES: &[&str] = &["get_settings"];
pub const CHANGE_NAMES: &[&str] = &["set_setting"];

/// Sections an agent never sees or changes: they switch off its own gates, run programs, point
/// Kubyl at other servers or change what gets installed.
pub const DENIED_SECTIONS: &[&str] = &[
    "mcp",
    "agent",
    "helm",
    "kubernetes",
    "kubeconfig_editor",
    "terminal",
    "files",
    "argocd",
    "prometheus",
    "self_update",
    "updates",
    "webview",
];

/// How tools reach the app's settings (they live on the main thread).
pub trait SettingsAccess: Send + Sync + 'static {
    /// Every setting with its current value.
    fn catalog(&self) -> BoxFuture<'static, Result<Vec<Page>, String>>;
    /// Sets the value at `path`, or resets it with `None`, and saves settings.json.
    /// `expected` is the value the user saw when approving; a different current value
    /// refuses the change (it was changed meanwhile).
    fn set(
        &self,
        path: Vec<String>,
        value: Option<Value>,
        expected: Value,
    ) -> BoxFuture<'static, Result<(), String>>;
}

/// What a [`ChannelSettings`] sends to the main thread.
pub enum SettingsRequest {
    Catalog {
        reply: oneshot::Sender<Vec<Page>>,
    },
    Set {
        path: Vec<String>,
        value: Option<Value>,
        expected: Value,
        reply: oneshot::Sender<Result<(), String>>,
    },
}

/// A [`SettingsAccess`] that sends its requests to the thread that owns the settings.
#[derive(Clone)]
pub struct ChannelSettings {
    requests: mpsc::UnboundedSender<SettingsRequest>,
}

/// The requests of a [`ChannelSettings`], to answer on the owning thread.
pub type SettingsInbox = mpsc::UnboundedReceiver<SettingsRequest>;

pub fn channel() -> (ChannelSettings, SettingsInbox) {
    let (requests, inbox) = mpsc::unbounded();
    (ChannelSettings { requests }, inbox)
}

const UNAVAILABLE: &str = "Kubyl's settings aren't available here.";

impl SettingsAccess for ChannelSettings {
    fn catalog(&self) -> BoxFuture<'static, Result<Vec<Page>, String>> {
        let requests = self.requests.clone();
        Box::pin(async move {
            let (reply, answer) = oneshot::channel();
            requests
                .unbounded_send(SettingsRequest::Catalog { reply })
                .map_err(|_| UNAVAILABLE.to_string())?;
            answer.await.map_err(|_| UNAVAILABLE.to_string())
        })
    }

    fn set(
        &self,
        path: Vec<String>,
        value: Option<Value>,
        expected: Value,
    ) -> BoxFuture<'static, Result<(), String>> {
        let requests = self.requests.clone();
        Box::pin(async move {
            let (reply, answer) = oneshot::channel();
            requests
                .unbounded_send(SettingsRequest::Set {
                    path,
                    value,
                    expected,
                    reply,
                })
                .map_err(|_| UNAVAILABLE.to_string())?;
            answer.await.map_err(|_| UNAVAILABLE.to_string())?
        })
    }
}

/// Whether `item` may be seen and changed by an agent.
pub fn offered(item: &Item) -> bool {
    let section = item.path.first().map(String::as_str).unwrap_or_default();
    // Top-level items (theme, fonts…) have a one-element path; sections have more.
    let guarded = item.path.len() > 1 && DENIED_SECTIONS.contains(&section)
        || item.path.len() == 1 && DENIED_SECTIONS.contains(&section);
    !guarded
        && matches!(
            item.control,
            Control::Toggle
                | Control::Integer { .. }
                | Control::Number { .. }
                | Control::Choice { .. }
        )
}

fn offered_items(pages: &[Page]) -> Vec<(&Page, &Item)> {
    pages
        .iter()
        .flat_map(|page| {
            page.groups
                .iter()
                .flat_map(move |group| group.items.iter().map(move |item| (page, item)))
        })
        .filter(|(_, item)| offered(item))
        .collect()
}

pub fn read_definitions() -> Vec<Value> {
    vec![json!({
        "name": "get_settings",
        "description": "Kubyl settings you may change with set_setting (toggles, numbers, fixed choices): key, value, default, meaning.",
        "inputSchema": {
            "type": "object",
            "properties": {"filter": {"type": "string", "description": "Only settings whose key, title or description contains these words."}},
            "required": [],
            "additionalProperties": false,
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false },
    })]
}

pub fn change_definitions() -> Vec<Value> {
    vec![json!({
        "name": "set_setting",
        "description": "Change one setting from get_settings. The user approves; `value: null` resets it.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "key": {"type": "string", "description": "As get_settings shows it, e.g. `logs.wrap_lines`."},
                "value": {"description": "A boolean, a number or one of the choices; null resets."},
            },
            "required": ["key", "value"],
            "additionalProperties": false,
        },
        "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false },
    })]
}

fn access(context: &ToolContext) -> Result<&Arc<dyn SettingsAccess>, String> {
    context
        .settings
        .as_ref()
        .ok_or_else(|| UNAVAILABLE.to_string())
}

pub(crate) async fn call(
    context: &ToolContext,
    name: &str,
    args: &Value,
) -> Option<Result<String, String>> {
    match name {
        "get_settings" => Some(get_settings(context, args).await),
        _ => None,
    }
}

pub(crate) async fn check(
    context: &ToolContext,
    name: &str,
    args: &Value,
) -> Option<Result<Checked, String>> {
    match name {
        "set_setting" => Some(check_set(context, args).await),
        _ => None,
    }
}

fn describe(item: &Item) -> String {
    let kind = match &item.control {
        Control::Toggle => "true or false".to_string(),
        Control::Integer { min, max, .. } => match (min, max) {
            (Some(min), Some(max)) => format!("whole number {min} to {max}"),
            (Some(min), None) => format!("whole number, at least {min}"),
            (None, Some(max)) => format!("whole number, at most {max}"),
            _ => "whole number".into(),
        },
        Control::Number { .. } => "number".into(),
        Control::Choice { options, .. } => format!(
            "one of {}",
            options
                .iter()
                .map(|o| o.value.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => String::new(),
    };
    let mut line = format!(
        "{} = {}  (default {}; {kind})",
        item.key(),
        item.value,
        item.default
    );
    if let Some(description) = &item.description {
        line.push_str(&format!(
            "\n    {}",
            description.split_whitespace().collect::<Vec<_>>().join(" ")
        ));
    }
    line
}

async fn get_settings(context: &ToolContext, args: &Value) -> Result<String, String> {
    let pages = access(context)?.catalog().await?;
    let filter = crate::tools::str_arg(args, "filter");
    let mut out = String::new();
    let mut shown = 0;
    for (page, item) in offered_items(&pages) {
        if filter.is_some_and(|f| !item.matches(f)) {
            continue;
        }
        shown += 1;
        if shown == 1 || !out.contains(&format!("[{}]", page.title)) {
            out.push_str(&format!("\n[{}]\n", page.title));
        }
        out.push_str(&describe(item));
        out.push('\n');
    }
    if shown == 0 {
        return Ok("No settings you may change match.".into());
    }
    Ok(format!(
        "{shown} setting(s) you may change with set_setting:\n{out}"
    ))
}

/// The value as the user would write it in settings.json.
fn shown(value: &Value) -> String {
    match value {
        Value::Null => "(default)".into(),
        other => other.to_string(),
    }
}

/// `value` checked against how the setting is edited.
fn validate(item: &Item, value: &Value) -> Result<Value, String> {
    let wrong = |what: &str| format!("`{}` takes {what}, not {value}.", item.key());
    match &item.control {
        Control::Toggle => value
            .as_bool()
            .map(Value::Bool)
            .ok_or_else(|| wrong("true or false")),
        Control::Integer { min, max, .. } => {
            let number = value
                .as_i64()
                .or_else(|| {
                    value
                        .as_f64()
                        .filter(|f| f.fract() == 0.0 && f.abs() < 9.0e15)
                        .map(|f| f as i64)
                })
                .ok_or_else(|| wrong("a whole number"))?;
            if min.is_some_and(|m| (number as f64) < m) || max.is_some_and(|m| (number as f64) > m)
            {
                return Err(format!(
                    "`{}` must be between {} and {}.",
                    item.key(),
                    min.map_or("-∞".into(), |m| m.to_string()),
                    max.map_or("∞".into(), |m| m.to_string())
                ));
            }
            Ok(json!(number))
        }
        Control::Number { .. } => {
            let number = value
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or_else(|| wrong("a number"))?;
            // The window's rem size follows this; the zoom shortcuts keep it in 9 to 24.
            if item.key() == "ui_font_size" && !(9.0..=24.0).contains(&number) {
                return Err(format!("`{}` must be between 9 and 24.", item.key()));
            }
            Ok(json!(number))
        }
        Control::Choice { options, .. } => {
            let text = value.as_str().ok_or_else(|| wrong("one of the choices"))?;
            if options.iter().any(|o| o.value == text) {
                Ok(json!(text))
            } else {
                Err(format!(
                    "`{}` takes one of {}, not `{text}`.",
                    item.key(),
                    options
                        .iter()
                        .map(|o| o.value.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            }
        }
        _ => Err(format!("`{}` can't be changed from here.", item.key())),
    }
}

async fn check_set(context: &ToolContext, args: &Value) -> Result<Checked, String> {
    let access = access(context)?.clone();
    let key = required(args, "key")?;
    let value = args
        .get("value")
        .ok_or("`value` is required (null resets the setting).")?;
    let pages = access.catalog().await?;
    let Some((_, item)) = offered_items(&pages)
        .into_iter()
        .find(|(_, item)| item.key() == key)
    else {
        return Err(format!(
            "`{key}` isn't a setting you may change. get_settings lists them; paths, URLs, commands, credentials and the MCP and agent settings are never offered."
        ));
    };
    let new = if value.is_null() {
        None
    } else {
        Some(validate(item, value)?)
    };
    let target = new.clone().unwrap_or_else(|| item.default.clone());
    if target == item.value && (new.is_some() || !item.set) {
        return Ok(Checked::Nothing(format!(
            "Nothing would change: {key} is already {}.",
            shown(&item.value)
        )));
    }
    let mut proposal = proposal(
        context,
        match &new {
            Some(new) => format!(
                "Change setting {key} from {} to {}",
                shown(&item.value),
                shown(new)
            ),
            None => format!(
                "Reset setting {key} to its default ({})",
                shown(&item.default)
            ),
        },
    )?;
    proposal.docs.push(ChangeDoc {
        label: format!("settings.json: {key}"),
        old: Some(format!("{key}: {}\n", shown(&item.value))),
        new: format!("{key}: {}\n", shown(&target)),
    });
    let (path, key) = (item.path.clone(), key.to_string());
    let expected = item.value.clone();
    Ok(Checked::Change(Box::new((
        proposal,
        Action::Run(Job::local(move || async move {
            access
                .set(path, new.clone(), expected)
                .await
                .map(|()| match new {
                    Some(new) => format!("Set {key} to {}.", shown(&new)),
                    None => format!("Reset {key} to its default."),
                })
                .map_err(|e| format!("The setting wasn't saved: {e}"))
        })),
    ))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &[&str], control: Control) -> Item {
        Item {
            path: path.iter().map(|p| p.to_string()).collect(),
            title: "x".into(),
            description: None,
            control,
            value: json!(false),
            default: json!(false),
            set: false,
        }
    }

    #[test]
    fn only_toggles_numbers_and_choices_outside_the_guarded_sections_are_offered() {
        assert!(offered(&item(&["logs", "wrap_lines"], Control::Toggle)));
        assert!(offered(&item(
            &["theme"],
            Control::Choice {
                options: vec![],
                nullable: false
            }
        )));
        assert!(offered(&item(
            &["explorer", "page"],
            Control::Integer {
                min: None,
                max: None,
                nullable: false
            }
        )));
        // Free text and lists could carry a path, a URL or a command.
        assert!(!offered(&item(
            &["logs", "path"],
            Control::Text { nullable: false }
        )));
        assert!(!offered(&item(&["logs", "x"], Control::StringList)));
        assert!(!offered(&item(&["logs", "x"], Control::Json)));
        // Whatever its type, a guarded section stays out.
        for section in DENIED_SECTIONS {
            assert!(
                !offered(&item(&[section, "flag"], Control::Toggle)),
                "{section}"
            );
        }
    }

    #[test]
    fn values_are_checked_against_how_the_setting_is_edited() {
        let toggle = item(&["a", "b"], Control::Toggle);
        assert_eq!(validate(&toggle, &json!(true)), Ok(json!(true)));
        assert!(validate(&toggle, &json!("true")).is_err());
        let count = item(
            &["a", "n"],
            Control::Integer {
                min: Some(1.0),
                max: Some(10.0),
                nullable: false,
            },
        );
        assert_eq!(validate(&count, &json!(5)), Ok(json!(5)));
        assert_eq!(validate(&count, &json!(5.0)), Ok(json!(5)));
        assert!(validate(&count, &json!(0)).is_err() && validate(&count, &json!(11)).is_err());
        assert!(validate(&count, &json!(1.5)).is_err());
        let choice = item(
            &["a", "c"],
            Control::Choice {
                options: vec![kubyl_settings_core::catalog::Choice {
                    value: "panel".into(),
                    description: None,
                }],
                nullable: false,
            },
        );
        assert_eq!(validate(&choice, &json!("panel")), Ok(json!("panel")));
        assert!(
            validate(&choice, &json!("window")).is_err() && validate(&choice, &json!(1)).is_err()
        );
    }

    #[test]
    fn the_ui_font_size_stays_in_the_range_the_zoom_keys_use() {
        let font = item(&["ui_font_size"], Control::Number { nullable: false });
        for bad in [0.0, 8.9, 24.1, 1e9] {
            assert!(validate(&font, &json!(bad)).is_err(), "{bad}");
        }
        assert_eq!(validate(&font, &json!(13)).unwrap(), json!(13.0));
    }

    #[test]
    fn a_huge_whole_number_is_not_cast_into_range() {
        let count = item(
            &["x"],
            Control::Integer {
                min: Some(1.0),
                max: Some(100.0),
                nullable: false,
            },
        );
        assert!(validate(&count, &json!(1e300)).is_err());
    }
}
