//! A prompt for exec plugins that need the user. Those with `interactiveMode: Always` show their
//! output (stderr) and get typed lines on their stdin; any other plugin that asks for a device
//! code (AKS' `kubelogin`, `aws sso`) shows the code, a button for the page, and its output.

use std::time::Duration;

use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable, FontWeight,
    IntoElement, Render, Task, Window, div, prelude::*, px,
};
use gpui_component::WindowExt as _;
use gpui_component::dialog::DialogId;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::spinner::Spinner;
use kubyl_ui::{ActiveColors, Button, Icon, IconName, fonts, h_flex, sizes, u, v_flex};

use super::with_active_window;
use crate::auth::exec::{ExecPrompt, device_prompt, prompt_receiver, stop_all};

/// How long the copy button says "Copied".
const COPIED: Duration = Duration::from_secs(2);

pub(crate) fn init(cx: &mut App) {
    cx.on_app_quit(|_| {
        stop_all();
        async {}
    })
    .detach();
    let Some(mut prompts) = prompt_receiver() else {
        return;
    };
    cx.spawn(async move |cx| {
        while let Some(prompt) = prompts.next().await {
            cx.update(|cx| with_active_window(cx, |window, cx| open(prompt, window, cx)));
        }
    })
    .detach();
}

fn open(prompt: ExecPrompt, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| ExecPromptView::new(prompt, window, cx));
    let dialog_view = view.clone();
    let id = window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .w(px(560.))
            .margin_top(px(120.))
            .p_0()
            .bg(cx.colors().panel)
            .close_button(false)
            .keyboard(false)
            .overlay_closable(false)
            .content({
                let view = dialog_view.clone();
                move |content, _, _| content.child(view.clone())
            })
    });
    view.update(cx, |view, _| view.dialog = Some(id));
    let focus = view.focus_handle(cx);
    window.focus(&focus, cx);
}

struct ExecPromptView {
    context: String,
    command: String,
    output: String,
    /// `None`: the plugin runs non-interactively.
    input: Option<Entity<InputState>>,
    cancel: Option<futures::channel::oneshot::Sender<()>>,
    focus: FocusHandle,
    /// Its own dialog: with several clusters signing in, another one may be on top.
    dialog: Option<DialogId>,
    /// Just copied the code; the task takes the note away again.
    copied: Option<Task<()>>,
    _reader: Task<()>,
    _subscription: Option<gpui::Subscription>,
}

impl ExecPromptView {
    fn new(prompt: ExecPrompt, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ExecPrompt {
            context,
            command,
            mut output,
            input: stdin,
            cancel,
        } = prompt;
        let (input, subscription) = stdin
            .map(|stdin| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx).placeholder("Type a response and press enter")
                });
                let subscription = cx.subscribe_in(
                    &input,
                    window,
                    move |_, input, event: &InputEvent, window, cx| {
                        if let InputEvent::PressEnter { .. } = event {
                            let line = input.read(cx).value().to_string();
                            stdin.unbounded_send(line).ok();
                            input.update(cx, |input, cx| input.set_value("", window, cx));
                        }
                    },
                );
                (input, subscription)
            })
            .unzip();
        let reader = cx.spawn_in(window, async move |this, cx| {
            while let Some(chunk) = output.next().await {
                if this
                    .update(cx, |this, cx| {
                        this.output.push_str(&chunk);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            // The plugin exited.
            this.update_in(cx, |this, window, cx| this.close(window, cx))
                .ok();
        });
        Self {
            context,
            command,
            output: String::new(),
            input,
            cancel: Some(cancel),
            focus: cx.focus_handle(),
            dialog: None,
            copied: None,
            _reader: reader,
            _subscription: subscription,
        }
    }

    fn copy(&mut self, code: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()));
        self.copied = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED).await;
            this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
    }
}

/// Gone without an answer (its window was closed, another view closed its dialog): the plugin
/// would wait where nobody sees it.
impl Drop for ExecPromptView {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.send(()).ok();
        }
    }
}

impl Focusable for ExecPromptView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.input {
            Some(input) => input.read(cx).focus_handle(cx),
            None => self.focus.clone(),
        }
    }
}

impl Render for ExecPromptView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let title = if self.input.is_some() {
            format!("{} needs input ({})", self.command, self.context)
        } else {
            format!("Sign in to {}", self.context)
        };
        let device = device_prompt(&self.output).map(|device| {
            let (url, link) = (device.url.clone(), device.url.clone());
            let (code, code_only) = (device.code.clone(), device.code.clone());
            v_flex()
                .gap(u(10.0))
                .child(
                    h_flex()
                        .gap(u(4.0))
                        .text_size(u(12.0))
                        .text_color(colors.text_muted)
                        .child("Enter this code at")
                        .child(
                            div()
                                .id("exec-page")
                                .cursor_pointer()
                                .text_color(colors.accent)
                                .hover(|s| s.underline())
                                .on_click(move |_, _, _| {
                                    open::that_detached(&link).ok();
                                })
                                .child(device.url),
                        ),
                )
                .child(
                    h_flex()
                        .gap(u(10.0))
                        .child(
                            // As tall as the buttons next to it.
                            h_flex()
                                .h(u(28.0))
                                .font_family(fonts::MONO)
                                .text_size(u(15.0))
                                .px(u(10.0))
                                .rounded(u(sizes::RADIUS))
                                .bg(colors.input_background)
                                .border_1()
                                .border_color(colors.border)
                                .child(device.code),
                        )
                        .child(
                            Button::new("open-exec-page")
                                .primary()
                                .label("Copy & open")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.copy(&code, cx);
                                    open::that_detached(&url).ok();
                                })),
                        )
                        // For signing in on another device or in another browser.
                        .child(
                            Button::new("copy-exec-code")
                                .label(if self.copied.is_some() {
                                    "Copied"
                                } else {
                                    "Copy"
                                })
                                .when(self.copied.is_some(), |b| b.icon(IconName::Check))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.copy(&code_only, cx)),
                                ),
                        ),
                )
        });
        let waiting = device.is_some().then(|| {
            h_flex()
                .gap(u(8.0))
                .text_size(u(12.0))
                .text_color(colors.text_muted)
                .child(Spinner::new().color(colors.accent))
                .child("Waiting for you to sign in…")
        });
        v_flex()
            .track_focus(&self.focus)
            .text_color(colors.text)
            .text_size(u(13.0))
            .child(
                h_flex()
                    .gap(u(10.0))
                    .px(u(16.0))
                    .py(u(14.0))
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .child(
                        Icon::new(IconName::Terminal)
                            .size(16.0)
                            .color(colors.accent),
                    )
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    ),
            )
            .child(
                v_flex()
                    .p(u(16.0))
                    .gap(u(10.0))
                    .children(device)
                    .child(
                        div()
                            .id("exec-output")
                            .map(|output| match &self.input {
                                Some(_) => output.h(u(200.0)),
                                None => output.max_h(u(200.0)),
                            })
                            .overflow_y_scroll()
                            .p(u(10.0))
                            .rounded(u(6.0))
                            .bg(colors.background)
                            .border_1()
                            .border_color(colors.border_variant)
                            .font_family(fonts::MONO)
                            .text_size(u(12.0))
                            .whitespace_normal()
                            .child(if self.output.is_empty() {
                                "Waiting for output…".to_string()
                            } else {
                                self.output.trim_end().to_string()
                            }),
                    )
                    .children(
                        self.input
                            .as_ref()
                            .map(|input| Input::new(input).mask_toggle()),
                    ),
            )
            .child(
                h_flex()
                    .px(u(16.0))
                    .py(u(12.0))
                    .border_t_1()
                    .border_color(colors.border_variant)
                    .children(waiting)
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel-exec")
                            .danger()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(cancel) = this.cancel.take() {
                                    cancel.send(()).ok();
                                }
                                this.close(window, cx);
                            })),
                    ),
            )
    }
}
