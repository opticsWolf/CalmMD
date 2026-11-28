use super::*;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};

impl ResearchPanel {
    pub(super) fn cancel_load(&mut self) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.loading_model = None;
        if let Some(request) = self.load_request.take() {
            request.abort();
        }
    }

    fn select_model(&mut self, name: String, cx: &mut Context<Self>) {
        if self.busy || name.is_empty() {
            return;
        }
        self.settings.provider_mut(self.provider).selected_model = name.clone();
        self.model_catalog.push(name);
        dedupe_models(&mut self.model_catalog);
        if let Err(error) = persist_research_settings(&self.services, &self.settings) {
            self.set_status(error, cx);
            return;
        }
        if self.provider == Provider::Ollama {
            self.preload(cx);
        }
        cx.notify();
    }

    pub(super) fn preload(&mut self, cx: &mut Context<Self>) {
        self.cancel_load();
        let generation = self.load_generation;
        let settings = &self.settings.ollama;
        let name = settings.selected_model.clone();
        let endpoint = format!("{}/api/generate", settings.base_url.trim_end_matches('/'));
        let key = settings.api_key.clone();
        let tuning = settings
            .model_profiles
            .get(&name)
            .copied()
            .unwrap_or_default()
            .local;
        self.loading_model = Some((name.clone(), std::time::Instant::now()));
        let request = self
            .services
            .runtime_handle()
            .spawn(warm_model(endpoint, key, name, tuning));
        self.load_request = Some(request.abort_handle());
        cx.spawn(async move |view, cx| {
            while !request.is_finished() {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
                if !view
                    .update(cx, |v, cx| {
                        cx.notify();
                        v.load_generation == generation
                    })
                    .unwrap_or(false)
                {
                    return;
                }
            }
            let result = request.await;
            let _ = view.update(cx, |v, cx| {
                if v.load_generation != generation {
                    return;
                }
                v.loading_model = None;
                v.load_request = None;
                let message = match result {
                    Ok(Ok((name, time))) => format!(
                        "{} · {} · {} {}{}",
                        name,
                        tr(cx, "Ready"),
                        tuning.context_tokens,
                        tr(cx, "context tokens"),
                        time.map(|ns| format!(" · {:.1} s", ns as f64 / 1e9))
                            .unwrap_or_default()
                    ),
                    Ok(Err(error)) => error,
                    Err(error) => error.to_string(),
                };
                v.set_status(message, cx);
            });
        })
        .detach();
        cx.notify();
    }
}

async fn warm_model(
    endpoint: String,
    key: String,
    name: String,
    tuning: OllamaTuning,
) -> Result<(String, Option<u64>), String> {
    let client = rig_reqwest::reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())?;
    let mut request=client.post(endpoint).json(&serde_json::json!({
        "model":name,"prompt":"","stream":false,"keep_alive":format!("{}m",tuning.keep_alive_minutes),
        "options":{"num_ctx":tuning.context_tokens}
    }));
    if !key.is_empty() {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.map_err(|e| e.to_string())?;
    let status = response.status();
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|e| format!("{name}: HTTP {status}: {e}"))?;
    if !status.is_success() || body["done"] != true || body.get("error").is_some() {
        return Err(format!(
            "{name}: {}",
            body["error"].as_str().unwrap_or(status.as_str())
        ));
    }
    Ok((name, body["load_duration"].as_u64()))
}

pub(super) fn model_picker(
    models: Vec<String>,
    selected: String,
    busy: bool,
    panel: Entity<ResearchPanel>,
    cx: &App,
) -> impl IntoElement {
    Button::new("choose-research-model")
        .icon(IconName::ChevronDown)
        .ghost()
        .compact()
        .disabled(busy)
        .tooltip(tr(cx, "Choose model"))
        .accessibility_label(tr(cx, "Choose model"))
        .dropdown_menu(move |mut menu, _, cx| {
            for name in &models {
                let name = name.clone();
                let panel = panel.clone();
                menu = menu.item(
                    PopupMenuItem::new(name.clone())
                        .checked(name == selected)
                        .on_click(move |_, _, cx| {
                            panel.update(cx, |p, cx| p.select_model(name.clone(), cx))
                        }),
                );
            }
            let panel = panel.clone();
            menu.separator()
                .item(PopupMenuItem::new(tr(cx, "Enter model name…")).on_click(
                    move |_, window, cx| {
                        let panel = panel.clone();
                        crate::menu_dialogs::text_prompt(
                            window,
                            cx,
                            "Choose model",
                            "Model name",
                            "",
                            move |value, _, cx| {
                                if value.is_empty() {
                                    return Err("Enter a model name.".into());
                                }
                                panel.update(cx, |p, cx| p.select_model(value.into(), cx));
                                Ok(())
                            },
                        );
                    },
                ))
        })
}

#[derive(Clone)]
struct Draft {
    temperature: Entity<InputState>,
    top_p: Entity<InputState>,
    output: Entity<InputState>,
    context: Entity<InputState>,
    top_k: Entity<InputState>,
    repeat: Entity<InputState>,
    seed: Entity<InputState>,
    keep: Entity<InputState>,
    compaction: Rc<Cell<CompactionLevel>>,
    sampling: Rc<Cell<bool>>,
}
impl Draft {
    fn new(
        profile: ModelProfile,
        legacy: CompactionLevel,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let mut input =
            |value: String| cx.new(|cx| InputState::new(window, cx).default_value(value));
        Self {
            temperature: input(profile.temperature.to_string()),
            top_p: input(profile.top_p.to_string()),
            output: input(profile.max_tokens.to_string()),
            context: input(profile.local.context_tokens.to_string()),
            top_k: input(profile.local.top_k.to_string()),
            repeat: input(profile.local.repeat_penalty.to_string()),
            seed: input(profile.local.seed.to_string()),
            keep: input(profile.local.keep_alive_minutes.to_string()),
            compaction: Rc::new(Cell::new(profile.compaction.unwrap_or(legacy))),
            sampling: Rc::new(Cell::new(profile.send_sampling)),
        }
    }
    fn read(&self, local: bool, cx: &App) -> Result<ModelProfile, String> {
        fn number<T: std::str::FromStr + PartialOrd>(
            input: &Entity<InputState>,
            label: &str,
            range: std::ops::RangeInclusive<T>,
            cx: &App,
        ) -> Result<T, String> {
            input
                .read(cx)
                .value()
                .trim()
                .parse()
                .ok()
                .filter(|n| range.contains(n))
                .ok_or_else(|| format!("{}: {}", tr(cx, label), tr(cx, "Invalid value")))
        }
        let tuning = if local {
            OllamaTuning {
                context_tokens: number(&self.context, "Context length", 512..=2_000_000, cx)?,
                top_k: number(&self.top_k, "Top K", 0..=1000, cx)?,
                repeat_penalty: number(&self.repeat, "Repeat penalty", 0.0..=10.0, cx)?,
                seed: number(&self.seed, "Seed", -1..=i32::MAX, cx)?,
                keep_alive_minutes: number(&self.keep, "Keep loaded (minutes)", 1..=1440, cx)?,
            }
        } else {
            OllamaTuning::default()
        };
        let max_tokens = number(&self.output, "Maximum output tokens", 1..=1_000_000, cx)?;
        if local && max_tokens >= u64::from(tuning.context_tokens) {
            return Err(tr(cx, "Output limit must be smaller than the context length.").into());
        }
        Ok(ModelProfile {
            temperature: number(&self.temperature, "Temperature", 0.0..=2.0, cx)?,
            top_p: number(&self.top_p, "Top P", 0.0..=1.0, cx)?,
            max_tokens,
            local: tuning,
            compaction: Some(self.compaction.get()),
            send_sampling: self.sampling.get(),
        })
    }
}

pub(super) fn model_settings(panel: Entity<ResearchPanel>, window: &mut Window, cx: &mut App) {
    let p = panel.read(cx);
    let provider = p.provider;
    let config = p.settings.provider(provider).clone();
    let legacy = p.settings.compaction_level;
    let models = p.model_catalog.clone();
    let current = Rc::new(RefCell::new(config.selected_model.clone()));
    let drafts = Rc::new(RefCell::new(HashMap::<String, Draft>::new()));
    let advanced = Rc::new(Cell::new(false));
    let error = Rc::new(RefCell::new(String::new()));
    window.open_dialog(cx, move |dialog, window, cx| {
        let model = current.borrow().clone();
        let draft = drafts
            .borrow_mut()
            .entry(model.clone())
            .or_insert_with(|| {
                Draft::new(
                    config
                        .model_profiles
                        .get(&model)
                        .copied()
                        .unwrap_or_default(),
                    legacy,
                    window,
                    cx,
                )
            })
            .clone();
        let (choice, list) = (current.clone(), models.clone());
        let selected = model.clone();
        let picker = Button::new("settings-model-list")
            .label(model.clone())
            .icon(IconName::ChevronDown)
            .dropdown_menu(move |mut menu, _, _| {
                for item in &list {
                    let name = item.clone();
                    let choice = choice.clone();
                    menu = menu.item(
                        PopupMenuItem::new(name.clone())
                            .checked(name == selected)
                            .on_click(move |_, window, _| {
                                *choice.borrow_mut() = name.clone();
                                window.refresh();
                            }),
                    );
                }
                menu
            });
        let mode = advanced.clone();
        let mut body = div()
            .id("model-settings-fields")
            .v_flex()
            .w_full()
            .max_h(px(430.))
            .overflow_y_scroll()
            .gap_2()
            .child(Label::new(config.name.clone()))
            .child(picker);
        if provider == Provider::Ollama {
            let mut modes = div().h_flex().gap_1();
            for (title, on) in [("Simple", false), ("Advanced", true)] {
                let mode = mode.clone();
                modes = modes.child(
                    Button::new(title)
                        .label(tr(cx, title))
                        .compact()
                        .toggled(mode.get() == on)
                        .on_click(move |_, window, _| {
                            mode.set(on);
                            window.refresh();
                        }),
                );
            }
            body = body.child(modes);
        } else {
            let toggle = draft.sampling.clone();
            body = body.child(
                Button::new("model-sampling")
                    .label(tr(cx, "Override provider sampling"))
                    .toggled(toggle.get())
                    .on_click(move |_, window, _| {
                        toggle.set(!toggle.get());
                        window.refresh();
                    }),
            );
        }
        let field = |body: Stateful<Div>, label: &'static str, input: &Entity<InputState>| {
            body.child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(Label::new(tr(cx, label))))
                    .child(div().w(px(155.)).child(Input::new(input))),
            )
        };
        body = field(body, "Maximum output tokens", &draft.output);
        if provider == Provider::Ollama || draft.sampling.get() {
            body = field(body, "Temperature", &draft.temperature);
            if advanced.get() || provider == Provider::OpenAi {
                body = field(body, "Top P", &draft.top_p);
            }
        }
        if provider == Provider::Ollama {
            body = field(body, "Context length", &draft.context);
            if advanced.get() {
                for (label, input) in [
                    ("Top K", &draft.top_k),
                    ("Repeat penalty", &draft.repeat),
                    ("Seed", &draft.seed),
                    ("Keep loaded (minutes)", &draft.keep),
                ] {
                    body = field(body, label, input);
                }
            }
        }
        let level = draft.compaction.clone();
        body = body.child(
            div()
                .h_flex()
                .justify_between()
                .items_center()
                .child(Label::new(tr(cx, "Auto-compaction")))
                .child(
                    Button::new("model-compaction")
                        .label(compaction_level_label(level.get(), cx))
                        .icon(IconName::ChevronDown)
                        .dropdown_menu(move |mut menu, _, cx| {
                            for option in [
                                CompactionLevel::Off,
                                CompactionLevel::Light,
                                CompactionLevel::Balanced,
                                CompactionLevel::Aggressive,
                            ] {
                                let level = level.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(compaction_level_label(option, cx))
                                        .checked(level.get() == option)
                                        .on_click(move |_, window, _| {
                                            level.set(option);
                                            window.refresh();
                                        }),
                                );
                            }
                            menu
                        }),
                ),
        );
        if !error.borrow().is_empty() {
            body = body.child(Label::new(error.borrow().clone()));
        }
        let (panel, drafts, error) = (panel.clone(), drafts.clone(), error.clone());
        dialog
            .title(tr(
                cx,
                if provider == Provider::Ollama {
                    "Ollama model settings"
                } else {
                    "Online model settings"
                },
            ))
            .w(px(480.))
            .child(body)
            .footer(
                div()
                    .h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("model-cancel")
                            .label(tr(cx, "Cancel"))
                            .on_click(|_, w, c| w.close_dialog(c)),
                    )
                    .child(
                        Button::new("model-save")
                            .label(tr(cx, "Save Settings"))
                            .primary()
                            .on_click(move |_, window, cx| {
                                let result = panel.update(cx, |panel, cx| {
                                    let mut settings = panel.settings.clone();
                                    let profile = settings.provider_mut(provider);
                                    for (name, draft) in drafts.borrow().iter() {
                                        profile.model_profiles.insert(
                                            name.clone(),
                                            draft
                                                .read(provider == Provider::Ollama, cx)
                                                .map_err(|e| format!("{name}: {e}"))?,
                                        );
                                    }
                                    profile.selected_model = model.clone();
                                    persist_research_settings(&panel.services, &settings)?;
                                    panel.settings = settings;
                                    if provider == Provider::Ollama {
                                        panel.preload(cx);
                                    }
                                    cx.notify();
                                    Ok::<_, String>(())
                                });
                                match result {
                                    Ok(()) => window.close_dialog(cx),
                                    Err(e) => {
                                        *error.borrow_mut() = e;
                                        window.refresh();
                                    }
                                }
                            }),
                    ),
            )
    });
}

#[cfg(test)]
mod tests {
    use super::{ResearchSettings, CompactionLevel, warm_model};

    #[test]
    fn legacy_compaction_and_per_model_overrides_round_trip() {
        let mut settings: ResearchSettings=serde_json::from_value(serde_json::json!({
            "compaction_level":"light","ollama":{"model_profiles":{"first":{"temperature":0.7},"second":{}}}
        })).unwrap();
        assert_eq!(
            settings.ollama.model_profiles["first"]
                .compaction
                .unwrap_or(settings.compaction_level),
            CompactionLevel::Light
        );
        settings
            .ollama
            .model_profiles
            .get_mut("first")
            .unwrap()
            .compaction = Some(CompactionLevel::Aggressive);
        let restored: ResearchSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(
            restored.ollama.model_profiles["first"].compaction,
            Some(CompactionLevel::Aggressive)
        );
        assert_eq!(
            restored.ollama.model_profiles["second"]
                .compaction
                .unwrap_or(restored.compaction_level),
            CompactionLevel::Light
        );
    }

    #[tokio::test]
    async fn warmup_sends_native_options_and_reads_reported_duration() {
        use std::io::{BufRead, BufReader, Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/api/generate", server.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                headers.push_str(&line);
            }
            assert!(headers.starts_with("POST /api/generate "));
            assert!(headers
                .to_lowercase()
                .contains("authorization: bearer fixture"));
            let len = headers
                .lines()
                .find_map(|l| {
                    l.to_lowercase()
                        .strip_prefix("content-length: ")
                        .and_then(|n| n.parse().ok())
                })
                .unwrap();
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let data: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(data["options"]["num_ctx"], 8192);
            assert_eq!(data["prompt"], "");
            assert_eq!(data["keep_alive"], "5m");
            let reply = r#"{"model":"fixture","done":true,"load_duration":12000000}"#;
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",reply.len(),reply).unwrap();
        });
        assert_eq!(
            warm_model(
                endpoint,
                "fixture".into(),
                "fixture".into(),
                Default::default()
            )
            .await
            .unwrap(),
            ("fixture".into(), Some(12_000_000))
        );
        worker.join().unwrap();
    }
}
