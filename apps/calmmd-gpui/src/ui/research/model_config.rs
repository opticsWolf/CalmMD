use super::*;
use gpui_kit::component::menu::PopupMenuItem;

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
        let mut settings = self.settings.clone();
        let provider = settings.provider_mut(self.provider);
        if provider.selected_model == name {
            return;
        }
        provider.selected_model = name.clone();
        provider.model_catalog.push(name.clone());
        dedupe_models(&mut provider.model_catalog);
        if let Err(error) = persist_research_settings(&self.services, &settings) {
            self.set_status(error, cx);
            return;
        }
        self.settings = settings;
        self.model_catalog.push(name);
        dedupe_models(&mut self.model_catalog);
        if self.provider == Provider::Ollama {
            self.preload(cx);
        }
        cx.notify();
    }

    pub(super) fn preload(&mut self, cx: &mut Context<Self>) {
        self.cancel_load();
        let generation = self.load_generation;
        let settings = &self.settings.ollama;
        if !settings.native() {
            return;
        }
        let name = settings.selected_model.clone();
        if name.is_empty() {
            return;
        }
        let endpoint = format!("{}/api/generate", settings.base_url.trim_end_matches('/'));
        let headers = match settings.headers() {
            Ok(h) => h,
            Err(e) => {
                self.set_status(e, cx);
                return;
            }
        };
        let tuning = settings
            .model_profiles
            .get(&name)
            .cloned()
            .unwrap_or_default()
            .local;
        self.loading_model = Some((name.clone(), std::time::Instant::now()));
        let request = self
            .services
            .runtime_handle()
            .spawn(warm_model_headers(endpoint, headers, name, tuning));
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

#[cfg(test)]
async fn warm_model(
    endpoint: String,
    key: String,
    name: String,
    tuning: OllamaTuning,
) -> Result<(String, Option<u64>), String> {
    let profile = ProviderSettings {
        api_key: key,
        ..Default::default()
    };
    warm_model_headers(endpoint, profile.headers()?, name, tuning).await
}
async fn warm_model_headers(
    endpoint: String,
    headers: rig_reqwest::reqwest::header::HeaderMap,
    name: String,
    tuning: OllamaTuning,
) -> Result<(String, Option<u64>), String> {
    let client = rig_reqwest::reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())?;
    let request=client.post(endpoint).headers(headers).json(&serde_json::json!({
        "model":name,"prompt":"","stream":false,"keep_alive":format!("{}m",tuning.keep_alive_minutes),
        "options":tuning.load_options()
    }));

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

fn research_chevron() -> Icon {
    Icon::new(IconName::ChevronDown)
}

pub(super) fn model_picker(
    this: &ResearchPanel,
    window: &mut Window,
    cx: &mut Context<ResearchPanel>,
) -> impl IntoElement + use<> {
    let selected = this.settings.provider(this.provider).selected_model.clone();
    let apply_panel = cx.entity().downgrade();
    floating_model_picker(
        "research-model",
        selected,
        this.model_catalog.clone(),
        this.busy,
        Anchor::BottomLeft,
        window,
        cx,
        move |name, _, cx| {
            let _ = apply_panel.update(cx, |panel, cx| panel.select_model(name, cx));
        },
    )
}

fn floating_model_picker(
    id: &'static str,
    selected: String,
    mut models: Vec<String>,
    disabled: bool,
    anchor: Anchor,
    window: &mut Window,
    cx: &mut App,
    apply: impl Fn(String, &mut Window, &mut App) + 'static,
) -> AnyElement {
    if !selected.is_empty() && !models.contains(&selected) {
        models.insert(0, selected.clone());
    }
    let label = tr(cx, "Choose model");
    let search = tr(cx, "Search models");
    floating::searchable(
        floating::Picker {
            id,
            selected,
            disabled,
            anchor,
            label,
            search,
            new_item_label: Some(tr(cx, "Use model ID")),
            items: models
                .into_iter()
                .map(|name| (name.clone(), name))
                .collect(),
        },
        window,
        cx,
        apply,
    )
}

fn reasoning_choices(native: bool) -> &'static [&'static str] {
    if native {
        &["Model Default", "Off / None", "On", "Low", "Medium", "High"]
    } else {
        &["Provider Default", "Off / None", "Low", "Medium", "High"]
    }
}

pub(super) fn thinking_picker(this: &ResearchPanel, cx: &mut Context<ResearchPanel>) -> AnyElement {
    let config = this.settings.provider(this.provider);
    let model = &config.selected_model;
    let choices = reasoning_choices(config.native());
    let saved = config
        .model_profiles
        .get(model)
        .map(|profile| profile.reasoning.as_str());
    let selected = choices
        .iter()
        .copied()
        .find(|&choice| Some(choice) == saved)
        .unwrap_or(choices[0]);

    let trigger = Button::new("research-thinking")
        .accessibility_label(tr(cx, "Thinking level"))
        .tooltip(tr(cx, "Thinking level"))
        .ghost()
        .compact()
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_1()
                .child(Icon::new(IconName::Brain).xsmall())
                .child(tr(
                    cx,
                    if selected == choices[0] {
                        "Default"
                    } else {
                        selected
                    },
                ))
                .child(research_chevron().xsmall()),
        );
    if this.busy || model.is_empty() {
        return trigger.disabled(true).into_any_element();
    }

    let panel = cx.entity().downgrade();
    trigger
        .floating_dropdown_aligned(Anchor::BottomRight, move |mut menu, _, cx| {
            for &choice in choices {
                let panel = panel.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr(cx, choice))
                        .checked(choice == selected)
                        .on_click(move |_, _, cx| {
                            let _ = panel.update(cx, |panel, cx| {
                                let provider = panel.settings.provider(panel.provider);
                                let name = provider.selected_model.clone();
                                if panel.busy
                                    || name.is_empty()
                                    || !reasoning_choices(provider.native()).contains(&choice)
                                {
                                    return;
                                }
                                let mut settings = panel.settings.clone();
                                settings
                                    .provider_mut(panel.provider)
                                    .model_profiles
                                    .entry(name)
                                    .or_default()
                                    .reasoning = choice.into();
                                match persist_research_settings(&panel.services, &settings) {
                                    Ok(()) => {
                                        panel.settings = settings;
                                        cx.notify();
                                    }
                                    Err(error) => panel.set_status(error, cx),
                                }
                            });
                        }),
                );
            }
            menu
        })
        .into_any_element()
}

const COMPACTION_PRESETS: &[(&str, u32)] = &[
    ("Off", 0),
    ("Aggressive", 45),
    ("Balanced", 75),
    ("Light", 88),
];

fn compaction_preset(context: u32, threshold: u32) -> Option<(&'static str, u32)> {
    COMPACTION_PRESETS
        .iter()
        .copied()
        .find(|&(_, percent)| threshold == context * percent / 100)
}

fn preset_percent(level: CompactionLevel) -> u32 {
    match level {
        CompactionLevel::Off => 0,
        CompactionLevel::Aggressive => 45,
        CompactionLevel::Balanced => 75,
        CompactionLevel::Light => 88,
    }
}

fn output_bounds(native: bool, advertised_limit: u32) -> (u32, u32) {
    let max = match advertised_limit {
        0 if native => 32768,
        0 => 65536,
        limit => limit,
    };
    (256.min(max), max)
}

#[derive(Clone)]
struct Draft {
    temperature: Entity<InputState>,
    top_p: Entity<InputState>,
    output: Entity<InputState>,
    provider_output: Rc<Cell<bool>>,
    context: Entity<InputState>,
    top_k: Entity<InputState>,
    repeat: Entity<InputState>,
    seed: Entity<InputState>,
    keep: Entity<InputState>,
    threshold: Entity<InputState>,
    compaction_context: Rc<Cell<u32>>,
    min_p: Entity<InputState>,
    last_n: Entity<InputState>,
    gpu: Entity<InputState>,
    threads: Entity<InputState>,
    batch: Entity<InputState>,
    reasoning: Rc<RefCell<String>>,
    instructions: Entity<TextareaState>,
    stops: Rc<RefCell<Vec<String>>>,
    stop_entry: Entity<InputState>,
    _stop_subscription: Rc<Subscription>,
    _context_subscription: Rc<Subscription>,
    editing_prompt: Rc<Cell<bool>>,
    compaction: Rc<Cell<CompactionLevel>>,
    sampling: Rc<Cell<bool>>,
}
impl Draft {
    fn new(
        profile: ModelProfile,
        legacy: CompactionLevel,
        local: bool,
        metadata: (u32, u32),
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let stops = Rc::new(RefCell::new(profile.stops));
        let stop_entry = cx
            .new(|c| InputState::new(window, c).placeholder("Add a stop sequence and press Enter"));
        let tokens = stops.clone();
        let sub = window.subscribe(&stop_entry, cx, move |field, event, w, c| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                let token = field.read(c).value().to_string();
                if !token.is_empty() {
                    if !tokens.borrow().contains(&token) {
                        tokens.borrow_mut().push(token);
                    }
                    field.update(c, |i, c| i.set_value("", w, c));
                    w.refresh();
                }
            }
        });
        let mut input = |value: String| {
            cx.new(|c| {
                let mut input = InputState::new(window, c).default_value(value);
                input.set_text_align(TextAlign::Right, c);
                input
            })
        };
        let context = if local {
            profile.local.context_tokens
        } else {
            profile
                .context
                .unwrap_or(if metadata.0 > 0 { metadata.0 } else { 128_000 })
        };
        let context = context.min(if metadata.0 > 0 {
            metadata.0
        } else {
            2_000_000
        });
        let threshold = profile.threshold.unwrap_or_else(|| {
            context * preset_percent(profile.compaction.unwrap_or(legacy)) / 100
        });
        let (min_output, max_output) = output_bounds(local, metadata.1);
        let context_field = input(context.to_string());
        Self {
            threshold: input(threshold.to_string()),
            compaction_context: Rc::new(Cell::new(context)),
            min_p: input(profile.local.min_p.to_string()),
            last_n: input(profile.local.repeat_last_n.to_string()),
            gpu: input(profile.local.num_gpu.to_string()),
            threads: input(profile.local.num_thread.to_string()),
            batch: input(profile.local.num_batch.to_string()),
            reasoning: Rc::new(RefCell::new(
                if local && profile.reasoning == "Provider Default" {
                    "Model Default".into()
                } else {
                    profile.reasoning
                },
            )),
            stops,
            stop_entry,
            _stop_subscription: Rc::new(sub),
            editing_prompt: Rc::new(Cell::new(false)),
            temperature: input(profile.temperature.to_string()),
            top_p: input(profile.top_p.to_string()),
            output: input(if profile.unlimited && local {
                "-1".into()
            } else {
                profile
                    .max_tokens
                    .clamp(u64::from(min_output), u64::from(max_output))
                    .to_string()
            }),
            provider_output: Rc::new(Cell::new(profile.use_provider_output)),
            context: context_field.clone(),
            top_k: input(profile.local.top_k.to_string()),
            repeat: input(profile.local.repeat_penalty.to_string()),
            seed: input(profile.local.seed.to_string()),
            keep: input(profile.local.keep_alive_minutes.to_string()),
            compaction: Rc::new(Cell::new(profile.compaction.unwrap_or(legacy))),
            sampling: Rc::new(Cell::new(profile.send_sampling)),
            _context_subscription: Rc::new(window.subscribe(
                &context_field,
                cx,
                |_, event, w, _| {
                    if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                        w.refresh();
                    }
                },
            )),
            instructions: cx
                .new(|c| TextareaState::new(window, c).default_value(profile.instructions)),
        }
    }
    fn read(
        &self,
        local: bool,
        online: bool,
        limits: (u32, u32),
        cx: &App,
    ) -> Result<ModelProfile, String> {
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
                top_k: number(&self.top_k, "Top K", 0..=200, cx)?,
                repeat_penalty: number(&self.repeat, "Repeat penalty", 0.5..=2.0, cx)?,
                seed: number(&self.seed, "Seed", -1..=i32::MAX, cx)?,
                keep_alive_minutes: number(&self.keep, "Keep loaded (minutes)", -1..=1440, cx)?,
                min_p: number(&self.min_p, "Min P", 0.0..=1.0, cx)?,
                repeat_last_n: number(&self.last_n, "Repeat last N", -1..=2048, cx)?,
                num_gpu: number(&self.gpu, "GPU layers", -1..=4096, cx)?,
                num_thread: number(&self.threads, "CPU threads", 0..=4096, cx)?,
                num_batch: number(&self.batch, "Batch size", 0..=131072, cx)?,
            }
        } else {
            OllamaTuning::default()
        };
        let unlimited = local && self.output.read(cx).value().trim() == "-1";
        let context: u32 = number(
            &self.context,
            "Context window",
            if local { 2048 } else { 512 }..=if limits.0 > 0 {
                limits.0
            } else if local {
                131072
            } else {
                2_000_000
            },
            cx,
        )?;
        let (min_output, max_output) = output_bounds(local, limits.1);
        let use_provider_output = online && self.provider_output.get();
        let max_tokens = if unlimited {
            256
        } else if use_provider_output {
            self.output
                .read(cx)
                .value()
                .trim()
                .parse::<u64>()
                .unwrap_or(4096)
                .clamp(u64::from(min_output), u64::from(max_output))
        } else {
            number(
                &self.output,
                "Maximum output tokens",
                u64::from(min_output)..=u64::from(max_output),
                cx,
            )?
        };
        if local && max_tokens >= u64::from(tuning.context_tokens) {
            return Err(tr(cx, "Output limit must be smaller than the context length.").into());
        }
        Ok(ModelProfile {
            temperature: number(&self.temperature, "Temperature", 0.0..=2.0, cx)?,
            top_p: number(&self.top_p, "Top P", 0.0..=1.0, cx)?,
            context: Some(context),
            threshold: Some(
                number::<u32>(&self.threshold, "Compaction threshold", 0..=2_000_000, cx)?
                    .min(context),
            ),
            reasoning: self.reasoning.borrow().clone(),
            instructions: self.instructions.read(cx).value().to_string(),
            stops: {
                let mut tokens = self.stops.borrow().clone();
                let pending = self.stop_entry.read(cx).value().to_string();
                if !pending.is_empty() && !tokens.contains(&pending) {
                    tokens.push(pending);
                }
                tokens
            },
            unlimited,
            max_tokens,
            use_provider_output,
            local: tuning,
            compaction: Some(self.compaction.get()),
            send_sampling: self.sampling.get(),
        })
    }
}

fn range(
    label: &'static str,
    input: &Entity<InputState>,
    min: u32,
    max: u32,
    step: u32,
    disabled_value: Option<u32>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
    let value = disabled_value
        .unwrap_or_else(|| {
            input
                .read(cx)
                .value()
                .parse::<u32>()
                .unwrap_or(min)
                .clamp(min, max)
        })
        .clamp(min, max);
    let slider = window.use_keyed_state(
        (
            SharedString::from(format!(
                "{label}-{}-{min}-{max}-{disabled_value:?}",
                input.entity_id()
            )),
            0,
        ),
        cx,
        |w, c| {
            let state = c.new(|_| {
                SliderState::new()
                    .min(min as f32)
                    .max(max.max(min + 1) as f32)
                    .step(step as f32)
                    .default_value(value as f32)
            });
            let text = input.clone();
            let sub = w.subscribe(&state, c, move |_, event, w, c| {
                if let SliderEvent::Change(v) = event {
                    text.update(c, |i, c| i.set_value((v.start() as u32).to_string(), w, c));
                    w.refresh();
                }
            });
            let weak = state.downgrade();
            let sync = w.subscribe(input, c, move |field, event, w, c| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    if let Ok(n) = field.read(c).value().parse::<u32>() {
                        let n = n.clamp(min, max);
                        field.update(c, |i, c| i.set_value(n.to_string(), w, c));
                        let _ = weak.update(c, |s, c| s.set_value(n as f32, w, c));
                        w.refresh();
                    }
                }
            });
            (state, sub, sync)
        },
    );
    let state = slider.read(cx).0.clone();
    if state.read(cx).value().start() != value as f32 {
        state.update(cx, |state, cx| state.set_value(value as f32, window, cx));
    }
    div()
        .v_flex()
        .child(
            Slider::new(&state)
                .disabled(disabled_value.is_some() || min == max)
                .accessibility_label(label),
        )
        .child(
            div()
                .h_flex()
                .justify_between()
                .text_xs()
                .child(if min == 0 {
                    "Off".into()
                } else {
                    min.to_string()
                })
                .child(max.to_string()),
        )
}

pub(super) fn model_settings(panel: Entity<ResearchPanel>, window: &mut Window, cx: &mut App) {
    let p = panel.read(cx);
    let provider = p.provider;
    let config = p.settings.provider(provider).clone();
    let legacy = p.settings.compaction_level;
    let native = config.native();
    let info = Rc::new(RefCell::new(String::new()));
    let current = Rc::new(RefCell::new(config.selected_model.clone()));
    let drafts = Rc::new(RefCell::new(HashMap::<String, Draft>::new()));
    let advanced = Rc::new(Cell::new(false));
    let error = Rc::new(RefCell::new(String::new()));
    let placement = DialogPlacement::near(window);
    window.open_dialog(cx, move |dialog, window, cx| {
        let dialog = placement.apply(dialog, window.rem_size() * 37.5, px(620.), window, cx);
        let model = current.borrow().clone();
        let limits = panel
            .read(cx)
            .settings
            .provider(provider)
            .limits
            .get(&model)
            .copied()
            .unwrap_or_default();
        let draft = drafts
            .borrow_mut()
            .entry(model.clone())
            .or_insert_with(|| {
                Draft::new(
                    config
                        .model_profiles
                        .get(&model)
                        .cloned()
                        .unwrap_or_default(),
                    legacy,
                    native,
                    limits,
                    window,
                    cx,
                )
            })
            .clone();
        let choice = current.clone();
        let model_catalog = panel.read(cx).model_catalog.clone();
        let picker = floating_model_picker(
            "settings-model-list",
            model.clone(),
            model_catalog,
            false,
            Anchor::TopLeft,
            window,
            cx,
            move |name, window, _| {
                *choice.borrow_mut() = name;
                window.refresh();
            },
        );
        let mode = advanced.clone();
        let refresh_panel = panel.clone();
        let mut body = div()
            .id("model-settings-fields")
            .v_flex()
            .w_full()
            .max_h(px(535.))
            .overflow_y_scroll()
            .gap_2()
            .child(forms::hint(
                if native {
                    "General limits, inference settings, and hardware"
                } else {
                    "Select model, token limits, and context compaction"
                },
                cx,
            ))
            .child(
                div()
                    .h_flex()
                    .justify_between()
                    .items_center()
                    .child(Label::new("Model ID"))
                    .child(
                        Button::new("refresh-models")
                            .label("↻ Refresh list")
                            .ghost()
                            .compact()
                            .on_click(move |_, w, c| {
                                refresh_panel.update(c, |p, c| p.refresh_models(w, c))
                            }),
                    ),
            )
            .child(picker);
        if native {
            let (feedback, model, profile, runtime, p) = (
                info.clone(),
                model.clone(),
                config.clone(),
                panel.read(cx).services.runtime_handle().clone(),
                panel.clone(),
            );
            let details = feedback.clone();
            body = body.child(
                gpui_kit::component::popover::Popover::new("model-info-popover")
                    .content(move |_, _, _| {
                        div().max_w(px(380.)).p_2().child(details.borrow().clone())
                    })
                    .trigger(
                        Button::new("model-info")
                            .label("ⓘ Model info")
                            .ghost()
                            .compact(),
                    )
                    .on_open_change(move |open, w, c| {
                        if !open {
                            return;
                        }
                        *feedback.borrow_mut() = "Loading model details…".into();
                        let (profile, name) = (profile.clone(), model.clone());
                        let job = runtime.spawn(async move {
                            let value: Value = profile
                                .http()?
                                .post(format!(
                                    "{}/api/show",
                                    profile.base_url.trim_end_matches('/')
                                ))
                                .json(&serde_json::json!({"model":name}))
                                .send()
                                .await
                                .map_err(|e| e.to_string())?
                                .error_for_status()
                                .map_err(|e| e.to_string())?
                                .json()
                                .await
                                .map_err(|e| e.to_string())?;
                            let context = value["model_info"]
                                .as_object()
                                .and_then(|m| {
                                    m.iter().find(|(k, _)| k.ends_with(".context_length"))
                                })
                                .and_then(|(_, v)| v.as_u64())
                                .unwrap_or(0)
                                .min(2_000_000) as u32;
                            Ok::<_, String>((
                                format!(
                                    "{} · {} · {} context tokens",
                                    value["details"]["parameter_size"]
                                        .as_str()
                                        .unwrap_or("Unknown size"),
                                    value["details"]["quantization_level"]
                                        .as_str()
                                        .unwrap_or("Unknown quantization"),
                                    context
                                ),
                                context,
                            ))
                        });
                        let (feedback, p, model, handle) = (
                            feedback.clone(),
                            p.clone(),
                            model.clone(),
                            w.window_handle(),
                        );
                        c.spawn(async move |c| {
                            let result = job.await.map_err(|e| e.to_string()).and_then(|v| v);
                            let _ = handle.update(c, |_, w, c| {
                                *feedback.borrow_mut() = match result {
                                    Ok((msg, limit)) => {
                                        p.update(c, |p, _| {
                                            p.settings
                                                .ollama
                                                .limits
                                                .insert(model.clone(), (limit, 0));
                                        });
                                        format!("{model} · {msg}")
                                    }
                                    Err(e) => e,
                                };
                                w.refresh();
                            });
                        })
                        .detach();
                    }),
            );
            let mut tabs = div().h_flex().gap_1();
            for (name, on) in [("General", false), ("Advanced", true)] {
                let flag = mode.clone();
                tabs = tabs.child(
                    Button::new(name)
                        .label(name)
                        .when(flag.get() == on, |b| b.primary())
                        .on_click(move |_, w, _| {
                            flag.set(on);
                            w.refresh();
                        }),
                );
            }
            body = body.child(tabs);
        }
        let ctx_value = draft
            .context
            .read(cx)
            .value()
            .parse::<u32>()
            .unwrap_or(if native { 8192 } else { 128_000 })
            .clamp(512, 2_000_000);
        let (min_out, max_out) = output_bounds(native, limits.1);
        let online = provider == Provider::OpenAi;
        let use_provider_output = online && draft.provider_output.get();
        let provider_default = panel
            .read(cx)
            .settings
            .provider(provider)
            .output_defaults
            .get(&model)
            .copied();
        let advertised_output = (limits.1 > 0).then_some(limits.1);
        let displayed_output = provider_default.or(advertised_output);
        let numeric = |label: &'static str, input: &Entity<InputState>| {
            div()
                .v_flex()
                .flex_1()
                .gap_1()
                .child(Label::new(label))
                .child(forms::field(input).font_family("Consolas"))
        };
        let reason = forms::setting("reasoning", &draft.reasoning, reasoning_choices(native));
        body = body.child(
            div()
                .h_flex()
                .gap_3()
                .child(
                    div()
                        .v_flex()
                        .flex_1()
                        .child(Label::new("Reasoning effort"))
                        .child(reason),
                )
                .child(
                    div()
                        .v_flex()
                        .flex_1()
                        .child(Label::new("Context window"))
                        .child(
                            forms::field(&draft.context)
                                .font_family("Consolas")
                                .suffix(forms::hint("tokens", cx)),
                        ),
                ),
        );
        if native {
            body = body
                .child(forms::hint(
                    "Controls thinking for reasoning models such as Qwen3 and DeepSeek-R1.",
                    cx,
                ))
                .child(range(
                    "Context length",
                    &draft.context,
                    2048,
                    if limits.0 > 0 { limits.0 } else { 131072 },
                    1024,
                    None,
                    window,
                    cx,
                ))
                .child(forms::hint("A larger context uses more VRAM.", cx));
        }
        let output_mode = draft.provider_output.clone();
        let range_max = if use_provider_output {
            max_out.max(displayed_output.unwrap_or(0))
        } else {
            max_out
        };
        let range_min = if use_provider_output {
            min_out.min(displayed_output.unwrap_or(min_out))
        } else {
            min_out
        };
        body = body
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .child(Label::new(tr(cx, "Maximum output tokens")))
                    .child(div().flex_1())
                    .when(online, |row| {
                        row.child(forms::choice(
                            "output-mode",
                            if use_provider_output {
                                "Provider Default"
                            } else {
                                "Custom"
                            }
                            .into(),
                            &["Provider Default", "Custom"],
                            move |value, window, _| {
                                output_mode.set(value == "Provider Default");
                                window.refresh();
                            },
                        ))
                    })
                    .child(div().w(px(108.)).when_else(
                        use_provider_output,
                        |col| {
                            col.text_right().child(forms::hint(
                                displayed_output
                                    .map(|tokens| tokens.to_string())
                                    .unwrap_or_else(|| tr(cx, "Unknown").to_owned()),
                                cx,
                            ))
                        },
                        |col| col.child(forms::field(&draft.output).font_family("Consolas")),
                    )),
            )
            .child(range(
                "Output limit",
                &draft.output,
                range_min,
                range_max,
                256,
                use_provider_output.then_some(displayed_output.unwrap_or(range_min)),
                window,
                cx,
            ))
            .child(forms::hint(
                if use_provider_output && provider_default.is_none() {
                    if advertised_output.is_some() {
                        tr(
                            cx,
                            "Provider default unavailable. Showing the advertised model limit.",
                        )
                    } else {
                        tr(cx, "The provider does not publish an output token limit.")
                    }
                } else {
                    tr(cx, "Maximum length of a single assistant response")
                },
                cx,
            ));
        if native {
            let output = draft.output.clone();
            body = body.child(
                Button::new("unlimited")
                    .label("Unlimited (−1)")
                    .compact()
                    .ghost()
                    .on_click(move |_, w, c| output.update(c, |i, c| i.set_value("-1", w, c))),
            );
        }
        let raw = draft.threshold.read(cx).value().parse::<u32>().unwrap_or(0);
        let mut threshold = raw.min(ctx_value);
        if !draft.context.read(cx).focus_handle(cx).is_focused(window)
            && !draft.threshold.read(cx).focus_handle(cx).is_focused(window)
        {
            let previous = draft.compaction_context.replace(ctx_value);
            if previous != ctx_value {
                if let Some((_, percent)) = compaction_preset(previous, raw) {
                    threshold = ctx_value * percent / 100;
                }
            }
            if threshold != raw {
                draft.threshold.update(cx, |input, cx| {
                    input.set_value(threshold.to_string(), window, cx);
                });
            }
        }
        let preset = compaction_preset(ctx_value, threshold);
        let preset_label = |name, percent| {
            if percent == 0 {
                tr(cx, name).to_owned()
            } else {
                format!("{} · {percent}%", tr(cx, name))
            }
        };
        let mut choices = Vec::new();
        for &(name, percent) in COMPACTION_PRESETS {
            choices.push((
                preset_label(name, percent),
                ctx_value * percent / 100,
                preset == Some((name, percent)),
            ));
        }
        let selected = preset
            .map(|(name, percent)| preset_label(name, percent))
            .unwrap_or_else(|| format!("{} · {}%", tr(cx, "Custom"), threshold * 100 / ctx_value));
        let field = draft.threshold.clone();
        let preset_picker = Button::new("compaction-preset")
            .child(floating::trigger_label(selected))
            .accessibility_label(tr(cx, "Auto-compaction threshold"))
            .floating_dropdown(move |mut menu, _, _| {
                for (label, value, checked) in &choices {
                    let (field, value) = (field.clone(), *value);
                    menu = menu.item(
                        PopupMenuItem::new(label.clone())
                            .checked(*checked)
                            .on_click(move |_, window, cx| {
                                field.update(cx, |input, cx| {
                                    input.set_value(value.to_string(), window, cx)
                                });
                                window.refresh();
                            }),
                    );
                }
                menu.scrollable(false)
            });
        body = body
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(Label::new(tr(cx, "Auto-compaction threshold")))
                    .child(div().flex_1())
                    .child(preset_picker)
                    .child(
                        div()
                            .w(px(108.))
                            .child(forms::field(&draft.threshold).font_family("Consolas")),
                    ),
            )
            .child(range(
                "Auto-compaction",
                &draft.threshold,
                0,
                ctx_value,
                if native { 512 } else { 1024 },
                None,
                window,
                cx,
            ))
            .child(forms::hint(
                "Summarize older turns when conversation reaches this token limit",
                cx,
            ));
        if native {
            let keep = draft.keep.clone();
            let keep_value = keep.read(cx).value().to_string();
            body = body.child(
                div()
                    .h_flex()
                    .items_end()
                    .gap_2()
                    .child(numeric("Keep alive · minutes", &keep))
                    .child(forms::choice(
                        "keep-alive",
                        keep_value,
                        &[
                            "Unload immediately",
                            "5 minutes",
                            "30 minutes",
                            "Keep indefinitely",
                        ],
                        move |n, w, c| {
                            keep.update(c, |i, c| {
                                i.set_value(
                                    match n {
                                        "Unload immediately" => "0",
                                        "5 minutes" => "5",
                                        "30 minutes" => "30",
                                        _ => "-1",
                                    },
                                    w,
                                    c,
                                )
                            })
                        },
                    )),
            );
            if mode.get() {
                let flag = draft.sampling.clone();
                body = body.child(Label::new("Sampling parameters")).child(
                    gpui_kit::component::switch::Switch::new("sampling-override")
                        .label("Override Modelfile defaults")
                        .checked(flag.get())
                        .on_change(move |value, w, _| {
                            flag.set(*value);
                            w.refresh();
                        }),
                );
                if draft.sampling.get() {
                    for [left, right] in [
                        [("Temperature", &draft.temperature), ("Top P", &draft.top_p)],
                        [("Min P", &draft.min_p), ("Top K", &draft.top_k)],
                        [
                            ("Repeat penalty", &draft.repeat),
                            ("Repeat last N", &draft.last_n),
                        ],
                    ] {
                        body = body.child(
                            div()
                                .h_flex()
                                .gap_2()
                                .child(numeric(left.0, left.1))
                                .child(numeric(right.0, right.1)),
                        );
                    }
                }
                if draft.sampling.get() {
                    body = body
                        .child(numeric("Seed (−1 for random)", &draft.seed))
                        .child(Label::new("Stop sequences"))
                        .child(forms::field(&draft.stop_entry));
                    let mut chips = div().h_flex().flex_wrap().gap_1();
                    for (idx, text) in draft.stops.borrow().iter().enumerate() {
                        let tokens = draft.stops.clone();
                        let token = text.clone();
                        chips = chips.child(
                            Button::new(("stop", idx))
                                .label(format!("{text} ×"))
                                .compact()
                                .on_click(move |_, w, _| {
                                    tokens.borrow_mut().retain(|s| s != &token);
                                    w.refresh();
                                }),
                        );
                    }
                    body = body.child(chips);
                    let seed = draft.seed.clone();
                    body = body.child(
                        Button::new("randomize-seed")
                            .label("Randomize seed")
                            .ghost()
                            .compact()
                            .on_click(move |_, w, c| {
                                let n = SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .subsec_nanos();
                                seed.update(c, |i, c| i.set_value(n.to_string(), w, c));
                            }),
                    );
                }
                body = body
                    .child(Label::new("Hardware & performance"))
                    .child(numeric("GPU layers (−1 auto, 0 CPU only)", &draft.gpu))
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .child(numeric("CPU threads (0 auto)", &draft.threads))
                            .child(numeric("Batch size (0 auto)", &draft.batch)),
                    );
            }
        }
        let edit = draft.editing_prompt.clone();
        body = body.child(
            div()
                .border_t_1()
                .border_color(Theme::global(cx).border)
                .pt_2()
                .h_flex()
                .justify_between()
                .child(Label::new("System prompt / custom instructions"))
                .child(
                    Button::new("edit-instructions")
                        .label("Edit instructions →")
                        .ghost()
                        .on_click(move |_, w, _| {
                            edit.set(!edit.get());
                            w.refresh();
                        }),
                ),
        );
        if draft.editing_prompt.get() {
            body = body.child(Textarea::new(&draft.instructions).bordered(true));
        }
        if !error.borrow().is_empty() {
            body =
                body.child(Label::new(error.borrow().clone()).text_color(Theme::global(cx).danger));
        }
        let reset_drafts = drafts.clone();
        let reset_model = model.clone();
        let (panel, drafts, error) = (panel.clone(), drafts.clone(), error.clone());
        let config_id = config.id.clone();
        let badge = config.name.clone();
        dialog
            .title(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(tr(
                        cx,
                        if native {
                            "Ollama model settings"
                        } else if provider == Provider::Ollama {
                            "Local model settings"
                        } else {
                            "Online model settings"
                        },
                    ))
                    .child(
                        div()
                            .rounded_full()
                            .px_2()
                            .bg(Theme::global(cx).selection)
                            .text_sm()
                            .child(badge),
                    ),
            )
            .child(body)
            .footer(
                div()
                    .h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        Button::new("reset-model")
                            .label("Reset defaults")
                            .ghost()
                            .on_click(move |_, w, c| {
                                reset_drafts.borrow_mut().insert(
                                    reset_model.clone(),
                                    Draft::new(
                                        ModelProfile::default(),
                                        legacy,
                                        native,
                                        limits,
                                        w,
                                        c,
                                    ),
                                );
                                w.refresh();
                            }),
                    )
                    .child(div().flex_1())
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
                                    if panel.provider != provider
                                        || settings.provider(provider).id != config_id
                                    {
                                        return Err(
                                            "The provider changed. Reopen model settings.".into()
                                        );
                                    }
                                    if model.is_empty() {
                                        return Err("Enter a model ID.".into());
                                    }
                                    let profile = settings.provider_mut(provider);
                                    for (id, draft) in drafts.borrow().iter() {
                                        if id.is_empty() {
                                            continue;
                                        }
                                        profile.model_profiles.insert(
                                            id.clone(),
                                            draft
                                                .read(
                                                    native,
                                                    online,
                                                    profile
                                                        .limits
                                                        .get(id)
                                                        .copied()
                                                        .unwrap_or_default(),
                                                    cx,
                                                )
                                                .map_err(|e| format!("{id}: {e}"))?,
                                        );
                                    }
                                    profile.selected_model = model.clone();
                                    profile.model_catalog.push(model.clone());
                                    dedupe_models(&mut profile.model_catalog);
                                    persist_research_settings(&panel.services, &settings)?;
                                    panel.settings = settings;
                                    panel.model_catalog =
                                        initial_model_catalog(provider, &panel.settings);
                                    if provider == Provider::Ollama {
                                        panel.preload(cx);
                                    }
                                    panel.set_status("Model settings saved.".into(), cx);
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
    use super::{compaction_preset, warm_model, CompactionLevel, ModelProfile, ResearchSettings};

    #[test]
    fn composer_glow_rotates_and_keeps_a_smaller_outer_radius() {
        use super::super::composer_glow;
        use gpui_kit::{px, rgb};

        let accent = rgb(0x387fca).into();
        let (light_border, initial) = composer_glow(accent, false, 0.);
        let (rotated_border, rotated) = composer_glow(accent, false, 0.2);
        let (next_turn_border, next_turn) = composer_glow(accent, false, 1.5);
        assert_eq!(light_border.h, next_turn_border.h);
        assert_eq!(initial[1].offset, next_turn[1].offset);
        assert_ne!(light_border.a, next_turn_border.a);
        let (loop_border, loop_shadows) = composer_glow(
            accent,
            false,
            super::super::COMPOSER_GLOW_LOOP.as_secs_f32(),
        );
        assert_eq!(light_border.h, loop_border.h);
        assert!((light_border.a - loop_border.a).abs() < 0.0001);
        assert_eq!(initial[1].offset, loop_shadows[1].offset);
        assert!((initial[1].color.a - 0.67 * 0.8 * 0.78).abs() < 0.0001);
        let (dark_border, _) = composer_glow(accent, true, 0.);
        assert!(light_border.l > dark_border.l);
        assert_ne!(light_border.h, rotated_border.h);
        assert_ne!(light_border.a, rotated_border.a);
        assert_ne!(initial[1].offset, rotated[1].offset);
        assert!(!initial[0].inset);
        assert_eq!(initial[0].blur_radius, px(6.));
        assert_eq!(initial[0].spread_radius, px(2.));
        assert_eq!(initial.len(), 4);
        assert!(initial[1..]
            .iter()
            .all(|shadow| shadow.inset && shadow.blur_radius == px(12.)));
    }

    #[test]
    fn connection_feedback_tracks_the_tested_endpoint_and_credentials() {
        use super::ProviderSettings;

        let tested = ProviderSettings::opencode_go();
        let mut edited = tested.clone();
        edited.name = "Renamed".into();
        assert!(tested.same_connection(&edited));
        edited.api_key = "different-key".into();
        assert!(!tested.same_connection(&edited));
        edited.api_key.clear();
        edited.base_url = "http://localhost:8000/v1".into();
        assert!(!tested.same_connection(&edited));
    }

    #[test]
    fn provider_dropdown_hides_only_the_unconfigured_generic_entry() {
        use super::ProviderSettings;

        let mut placeholder = ProviderSettings::online("Online provider", "online");
        assert!(placeholder.is_online_placeholder());
        placeholder.base_url = "http://localhost:8080/v1".into();
        assert!(!placeholder.is_online_placeholder());

        let mut configured = ProviderSettings::online("Online provider", "online");
        configured.api_key = "test-key".into();
        assert!(!configured.is_online_placeholder());
        assert!(!ProviderSettings::opencode_go().is_online_placeholder());
    }

    #[test]
    fn model_search_prefers_exact_matches_and_supports_custom_ids() {
        let models = ["model-small", "model-large"].map(|name| (name.to_owned(), name.to_owned()));
        assert_eq!(super::floating::choice_for_query(&models, "", true), None);
        assert_eq!(
            super::floating::choice_for_query(&models, "model", true),
            None
        );
        assert_eq!(
            super::floating::choice_for_query(&models, "small", true).as_deref(),
            Some("model-small")
        );
        assert_eq!(
            super::floating::choice_for_query(&models, "MODEL-LARGE", true).as_deref(),
            Some("model-large")
        );
        assert_eq!(
            super::floating::choice_for_query(&models, "custom-model", true).as_deref(),
            Some("custom-model")
        );
    }

    #[test]
    fn saved_output_caps_keep_their_mode() {
        let old: ModelProfile =
            serde_json::from_value(serde_json::json!({"max_tokens": 54016})).unwrap();
        assert!(!old.use_provider_output);
        assert_eq!(old.max_tokens, 54016);

        let default = ModelProfile::default();
        let saved: ModelProfile =
            serde_json::from_value(serde_json::to_value(default).unwrap()).unwrap();
        assert!(saved.use_provider_output);
    }

    #[test]
    fn compaction_presets_match_their_slider_positions() {
        assert_eq!(compaction_preset(128_000, 0), Some(("Off", 0)));
        assert_eq!(compaction_preset(128_000, 57_600), Some(("Aggressive", 45)));
        assert_eq!(compaction_preset(128_000, 96_000), Some(("Balanced", 75)));
        assert_eq!(compaction_preset(128_000, 112_640), Some(("Light", 88)));
        assert_eq!(compaction_preset(128_000, 93_184), None);
    }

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
