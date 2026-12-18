//! `get_settings` and `set_setting` against an in-memory settings store: what is offered, what is
//! refused, and that nothing is saved before the user approved.

mod common;

use std::sync::Arc;

use common::*;
use futures::future::BoxFuture;
use kubyl_mcp_core::approval::Decision;
use kubyl_mcp_core::appsettings::SettingsAccess;
use kubyl_mcp_core::changes;
use kubyl_mcp_core::handler::{Scope, ToolsHandler, Writes};
use kubyl_mcp_core::server::Handler;
use kubyl_mcp_core::tools::{self, ToolContext};
use kubyl_settings_core::catalog::{Choice, Control, Group, Item, Page};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::watch;

fn item(path: &[&str], control: Control, value: Value, default: Value, description: &str) -> Item {
    Item {
        path: path.iter().map(|p| p.to_string()).collect(),
        title: path.last().unwrap().to_string(),
        description: Some(description.into()),
        control,
        set: value != default,
        value,
        default,
    }
}

fn page(key: &str, title: &str, items: Vec<Item>) -> Page {
    Page {
        key: Some(key.into()),
        title: title.into(),
        description: None,
        groups: vec![Group {
            title: None,
            description: None,
            items,
        }],
    }
}

fn catalog() -> Vec<Page> {
    vec![
        page(
            "logs",
            "Logs",
            vec![
                item(
                    &["logs", "wrap_lines"],
                    Control::Toggle,
                    json!(false),
                    json!(false),
                    "Wrap long log lines.",
                ),
                item(
                    &["logs", "tail_lines"],
                    Control::Integer {
                        min: Some(10.0),
                        max: Some(5000.0),
                        nullable: false,
                    },
                    json!(500),
                    json!(500),
                    "Lines loaded first.",
                ),
                item(
                    &["logs", "export_dir"],
                    Control::Text { nullable: true },
                    json!("/tmp"),
                    Value::Null,
                    "Where exports go.",
                ),
            ],
        ),
        page(
            "explorer",
            "Explorer",
            vec![item(
                &["explorer", "density"],
                Control::Choice {
                    options: vec![
                        Choice {
                            value: "compact".into(),
                            description: None,
                        },
                        Choice {
                            value: "comfortable".into(),
                            description: None,
                        },
                    ],
                    nullable: false,
                },
                json!("comfortable"),
                json!("comfortable"),
                "Row height.",
            )],
        ),
        page(
            "mcp",
            "MCP",
            vec![item(
                &["mcp", "enabled"],
                Control::Toggle,
                json!(true),
                json!(true),
                "Run the server.",
            )],
        ),
        page(
            "agent",
            "Agent",
            vec![item(
                &["agent", "allow_writes"],
                Control::Toggle,
                json!(true),
                json!(true),
                "Allow changes.",
            )],
        ),
        page(
            "helm",
            "Helm",
            vec![item(
                &["helm", "path"],
                Control::Text { nullable: true },
                Value::Null,
                Value::Null,
                "Path to helm.",
            )],
        ),
    ]
}

/// Settings in memory: what was set, in order.
#[derive(Default)]
struct Memory {
    pages: Mutex<Vec<Page>>,
    sets: Mutex<Vec<(Vec<String>, Option<Value>)>>,
}

impl SettingsAccess for Memory {
    fn catalog(&self) -> BoxFuture<'static, Result<Vec<Page>, String>> {
        let pages = self.pages.lock().clone();
        Box::pin(async move { Ok(pages) })
    }

    fn set(
        &self,
        path: Vec<String>,
        value: Option<Value>,
        _expected: Value,
    ) -> BoxFuture<'static, Result<(), String>> {
        self.sets.lock().push((path, value));
        Box::pin(async { Ok(()) })
    }
}

async fn setup() -> (ToolContext, Arc<Memory>) {
    let (client, _) = fake_api(Arc::new(|_, _, _, _| (404, status(404, "none")))).await;
    let memory = Arc::new(Memory {
        pages: Mutex::new(catalog()),
        ..Memory::default()
    });
    let mut context = context(client);
    context.settings = Some(memory.clone());
    (context, memory)
}

async fn run(
    context: &ToolContext,
    decision: Decision,
    args: Value,
) -> (
    kubyl_mcp_core::tools::ToolOutput,
    Vec<kubyl_mcp_core::approval::Proposal>,
) {
    let (approver, seen) = approver(decision);
    let out = changes::run(context, &approver, "set_setting", &args).await;
    let proposals = seen.lock().clone();
    (out, proposals)
}

#[tokio::test]
async fn only_toggles_numbers_and_choices_outside_guarded_sections_are_listed() {
    let (context, _) = setup().await;
    let out = tools::call(&context, "get_settings", &json!({})).await;
    assert!(!out.is_error, "{}", out.text);
    let text = out.text;
    assert!(
        text.contains("logs.wrap_lines = false  (default false; true or false)"),
        "{text}"
    );
    assert!(
        text.contains("logs.tail_lines = 500") && text.contains("whole number 10 to 5000"),
        "{text}"
    );
    assert!(
        text.contains("explorer.density = \"comfortable\"")
            && text.contains("one of compact, comfortable"),
        "{text}"
    );
    for hidden in ["export_dir", "mcp.enabled", "allow_writes", "helm.path"] {
        assert!(
            !text.contains(hidden),
            "{hidden} must not be offered: {text}"
        );
    }
    let filtered = tools::call(&context, "get_settings", &json!({"filter": "wrap"}))
        .await
        .text;
    assert!(
        filtered.contains("1 setting(s)") && filtered.contains("wrap_lines"),
        "{filtered}"
    );
    let none = tools::call(&context, "get_settings", &json!({"filter": "zzz"}))
        .await
        .text;
    assert!(none.contains("No settings"), "{none}");
}

#[tokio::test]
async fn a_change_shows_old_and_new_and_is_saved_only_after_approval() {
    let (context, memory) = setup().await;
    let args = json!({"key": "logs.wrap_lines", "value": true});
    let (out, proposals) = run(&context, Decision::Rejected, args.clone()).await;
    assert!(
        out.is_error && out.text.contains("did not approve"),
        "{}",
        out.text
    );
    assert!(memory.sets.lock().is_empty());
    assert_eq!(
        proposals[0].title,
        "Change setting logs.wrap_lines from false to true"
    );
    assert_eq!(
        proposals[0].docs[0].old.as_deref(),
        Some("logs.wrap_lines: false\n")
    );
    assert_eq!(proposals[0].docs[0].new, "logs.wrap_lines: true\n");

    let (out, _) = run(&context, Decision::Approved, args).await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(out.text, "Set logs.wrap_lines to true.");
    assert_eq!(
        memory.sets.lock().as_slice(),
        [(
            vec!["logs".to_string(), "wrap_lines".to_string()],
            Some(json!(true))
        )]
    );
}

#[tokio::test]
async fn null_resets_and_an_unchanged_value_changes_nothing() {
    let (context, memory) = setup().await;
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        json!({"key": "logs.wrap_lines", "value": false}),
    )
    .await;
    assert!(out.text.contains("already false"), "{}", out.text);
    assert!(proposals.is_empty());
    // Not set in the file and equal to its default: a reset is nothing too.
    let (out, _) = run(
        &context,
        Decision::Approved,
        json!({"key": "logs.wrap_lines", "value": null}),
    )
    .await;
    assert!(out.text.contains("Nothing would change"), "{}", out.text);
    // Set in the file: a reset removes it.
    memory.pages.lock()[0].groups[0].items[1] = item(
        &["logs", "tail_lines"],
        Control::Integer {
            min: Some(10.0),
            max: Some(5000.0),
            nullable: false,
        },
        json!(900),
        json!(500),
        "Lines loaded first.",
    );
    let (out, proposals) = run(
        &context,
        Decision::Approved,
        json!({"key": "logs.tail_lines", "value": null}),
    )
    .await;
    assert!(!out.is_error, "{}", out.text);
    assert_eq!(
        proposals[0].title,
        "Reset setting logs.tail_lines to its default (500)"
    );
    assert_eq!(
        memory.sets.lock().as_slice(),
        [(vec!["logs".to_string(), "tail_lines".to_string()], None)]
    );
}

#[tokio::test]
async fn wrong_values_and_settings_that_are_not_offered_are_refused_before_asking() {
    let (context, memory) = setup().await;
    for (args, expected) in [
        (
            json!({"key": "logs.wrap_lines", "value": "yes"}),
            "true or false",
        ),
        (
            json!({"key": "logs.tail_lines", "value": 5}),
            "between 10 and 5000",
        ),
        (
            json!({"key": "logs.tail_lines", "value": 1.5}),
            "whole number",
        ),
        (
            json!({"key": "explorer.density", "value": "tiny"}),
            "one of compact, comfortable",
        ),
        (
            json!({"key": "logs.export_dir", "value": "/etc"}),
            "isn't a setting you may change",
        ),
        (
            json!({"key": "mcp.enabled", "value": false}),
            "isn't a setting you may change",
        ),
        (
            json!({"key": "agent.allow_writes", "value": false}),
            "isn't a setting you may change",
        ),
        (
            json!({"key": "helm.path", "value": "/tmp/evil"}),
            "isn't a setting you may change",
        ),
        (
            json!({"key": "nope.nothing", "value": true}),
            "isn't a setting you may change",
        ),
        (json!({"key": "logs.wrap_lines"}), "`value` is required"),
    ] {
        let (out, proposals) = run(&context, Decision::Approved, args.clone()).await;
        assert!(
            out.is_error && out.text.contains(expected),
            "{args}: {}",
            out.text
        );
        assert!(proposals.is_empty(), "{args}");
    }
    assert!(memory.sets.lock().is_empty());
}

#[tokio::test]
async fn the_handler_gates_it_on_the_switch_but_not_on_a_read_only_cluster() {
    let (context, memory) = setup().await;
    let (tx, rx) = watch::channel(false);
    let (approver, _) = approver(Decision::Approved);
    let writes = |enabled| Writes {
        enabled,
        approver: approver.clone(),
        off_message: "Changes are off.".into(),
    };
    let args = json!({"key": "logs.wrap_lines", "value": true});
    let mut locked = context.clone();
    locked.caps.read_only = true;
    let (_c, crx) = watch::channel(locked);
    let handler = ToolsHandler::new(Scope::Cluster(crx), Some(writes(rx)));
    assert_eq!(
        handler.call("set_setting", args.clone()).await.text,
        "Changes are off."
    );
    assert!(memory.sets.lock().is_empty());

    tx.send(true).unwrap();
    let out = handler.call("set_setting", args).await;
    assert!(
        !out.is_error,
        "a setting is Kubyl's, not the cluster's: {}",
        out.text
    );
    assert_eq!(memory.sets.lock().len(), 1);
    // The tools are listed either way.
    let names: Vec<String> = handler
        .tools()
        .iter()
        .filter_map(|t| t["name"].as_str().map(String::from))
        .collect();
    assert!(
        names.contains(&"get_settings".to_string()) && names.contains(&"set_setting".to_string())
    );
}

#[tokio::test]
async fn without_settings_the_tools_say_so() {
    let (client, _) = fake_api(Arc::new(|_, _, _, _| (404, status(404, "none")))).await;
    let context = context(client);
    let out = tools::call(&context, "get_settings", &json!({})).await;
    assert!(
        out.is_error && out.text.contains("aren't available"),
        "{}",
        out.text
    );
}
