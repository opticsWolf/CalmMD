use super::*;
use gpui_kit::component::menu::PopupMenuItem;
pub(super) const ONLINE: &[&str] = &[
    "OpenCode Go",
    "OpenRouter",
    "Anthropic",
    "OpenAI",
    "Custom (OpenAI-Compatible)",
];
pub(super) const LOCAL: &[&str] = &[
    "Ollama",
    "LM Studio",
    "llama.cpp server",
    "Custom Local Endpoint",
];
pub(super) fn urls(p: &str) -> (&'static str, &'static str, &'static str) {
    match p {
        "Ollama" => ("http://localhost:11434", "", ""),
        "LM Studio" => (
            "http://localhost:1234/v1",
            "http://localhost:1234/v1/models",
            "",
        ),
        "llama.cpp server" => (
            "http://localhost:8080/v1",
            "http://localhost:8080/v1/models",
            "",
        ),
        "Custom Local Endpoint" => ("http://localhost:8000/v1", "", ""),
        "OpenCode Go" => (
            "https://opencode.ai/inference/go/openai/v1",
            "https://opencode.ai/inference/go/v1/models",
            "https://opencode.ai/auth",
        ),
        "OpenRouter" => (
            "https://openrouter.ai/api/v1",
            "https://openrouter.ai/api/v1/models",
            "https://openrouter.ai/settings/keys",
        ),
        "OpenAI" => (
            "https://api.openai.com/v1",
            "https://api.openai.com/v1/models",
            "https://platform.openai.com/api-keys",
        ),
        "Anthropic" => (
            "https://api.anthropic.com/v1",
            "https://api.anthropic.com/v1/models",
            "https://console.anthropic.com/settings/keys",
        ),
        _ => ("", "", ""),
    }
}
pub(super) fn choice(
    id: &'static str,
    value: String,
    items: &'static [&'static str],
    on_change: impl Fn(&'static str, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let change = Rc::new(on_change);
    Button::new(id)
        .accessibility_label(value.clone())
        .child(floating::trigger_label(value.clone()))
        .floating_dropdown(move |mut menu, _, _| {
            for &item in items {
                let change = change.clone();
                menu = menu.item(
                    PopupMenuItem::new(item)
                        .checked(value == item)
                        .on_click(move |_, w, c| change(item, w, c)),
                );
            }
            menu.scrollable(false)
        })
}
pub(super) fn setting(
    id: &'static str,
    cell: &Rc<RefCell<String>>,
    items: &'static [&'static str],
) -> impl IntoElement {
    let cell = cell.clone();
    let value = cell.borrow().clone();
    choice(id, value, items, move |v, w, _| {
        *cell.borrow_mut() = v.into();
        w.refresh();
    })
}
pub(super) fn field(input: &Entity<InputState>) -> Input {
    Input::new(input).bordered(true).focus_bordered(true)
}
pub(super) fn hint(text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    Label::new(text)
        .text_sm()
        .text_color(Theme::global(cx).muted_foreground)
}

pub(super) fn valid_url(url: &str) -> bool {
    rig_reqwest::reqwest::Url::parse(url).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.fragment().is_none()
    })
}

pub(super) async fn pull(
    client: &rig_reqwest::reqwest::Client,
    base: &str,
    name: &str,
    progress: tokio::sync::watch::Sender<(String, u32)>,
) -> Result<(), String> {
    let mut response = client
        .post(format!("{}/api/pull", base.trim_end_matches('/')))
        .timeout(std::time::Duration::from_secs(3600))
        .json(&serde_json::json!({"model":name,"stream":true}))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?;
    let mut buffer = Vec::new();
    let mut success = false;
    loop {
        let bytes = response.chunk().await.map_err(|e| e.to_string())?;
        let done = bytes.is_none();
        if let Some(chunk) = bytes {
            buffer.extend_from_slice(&chunk);
        } else {
            buffer.push(b'\n');
        }
        while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
            let line: Vec<_> = buffer.drain(..=end).collect();
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let event: Value = serde_json::from_slice(&line).map_err(|e| e.to_string())?;
            if let Some(error) = event["error"].as_str() {
                return Err(error.into());
            }
            let status = event["status"].as_str().unwrap_or("Pulling");
            success = status == "success";
            let pct = (event["completed"].as_u64().unwrap_or(0).saturating_mul(100)
                / event["total"].as_u64().unwrap_or(1).max(1))
            .min(100) as u32;
            progress.send_replace((
                if pct == 0 {
                    status.into()
                } else {
                    format!("{status} · {pct}%")
                },
                pct,
            ));
        }
        if done {
            break;
        }
    }
    if success {
        Ok(())
    } else {
        Err("Model pull ended before Ollama reported success.".into())
    }
}
