use super::*;
use crate::research_agent::{
    self, AgentEvent, CompactionLevel, CompactionSummary, OllamaTuning, Provider, ProviderOptions,
};
use calmmd_core::core::library::ModelFetchProgress;
use gpui_kit::{
    assets::IconName,
    component::{
        input::{InputEvent, InputState, Textarea, TextareaState},
        select::{Select, SelectEvent, SelectState},
        Icon, IndexPath,
    },
    Animation, AnimationExt, BoxShadow, Hsla,
};
use rig_core::providers::ollama;
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_ATTACHMENT_BYTES: usize = 1024 * 1024;
const MAX_IMAGE_ATTACHMENT_BYTES: usize = 8 * 1024 * 1024;
const MAX_ATTACHMENTS: usize = 5;
const MAX_TOTAL_ATTACHMENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_ACTIVITY_LINES: usize = 3;
const PROVIDER_SETTINGS_OPTION: &str = "⚙ Provider settings…";
const RESEARCH_SETTINGS_KEY: &str = "gpui/research-settings";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct ProviderSettings {
    id: String,
    name: String,
    base_url: String,
    models_endpoint: String,
    requires_session_id: bool,
    selected_model: String,
    model_catalog: Vec<String>,
    #[serde(skip)]
    api_key: String,
    model_profiles: HashMap<String, ModelProfile>,
}

impl Default for ProviderSettings {
    fn default() -> Self {
        Self {
            id: "ollama".into(),
            name: "Ollama (local)".into(),
            base_url: "http://localhost:11434".into(),
            models_endpoint: String::new(),
            requires_session_id: false,
            selected_model: "qwen3:8b".into(),
            model_catalog: Vec::new(),
            api_key: String::new(),
            model_profiles: HashMap::new(),
        }
    }
}

impl ProviderSettings {
    fn opencode_go() -> Self {
        Self {
            id: "opencode-go".into(),
            name: "OpenCode Go".into(),
            base_url: "https://opencode.ai/inference/go/openai/v1".into(),
            models_endpoint: "https://opencode.ai/inference/go/v1/models".into(),
            requires_session_id: true,
            selected_model: "kimi-k3".into(),
            model_catalog: Vec::new(),
            api_key: String::new(),
            model_profiles: HashMap::new(),
        }
    }

    fn online(name: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            base_url: "https://api.openai.com/v1".into(),
            models_endpoint: String::new(),
            requires_session_id: false,
            selected_model: "gpt-4.1-mini".into(),
            model_catalog: Vec::new(),
            api_key: String::new(),
            model_profiles: HashMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
struct ModelProfile {
    temperature: f64,
    top_p: f64,
    max_tokens: u64,
    compaction: Option<CompactionLevel>,
    local: OllamaTuning,
    send_sampling: bool,
}

impl Default for ModelProfile {
    fn default() -> Self {
        Self {
            temperature: 0.2,
            top_p: 0.9,
            max_tokens: 4096,
            compaction: None,
            local: Default::default(),
            send_sampling: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct ResearchSettings {
    provider: Provider,
    ollama: ProviderSettings,
    online_providers: Vec<ProviderSettings>,
    selected_online_provider_id: String,
    compaction_level: CompactionLevel,
}

impl Default for ResearchSettings {
    fn default() -> Self {
        Self {
            provider: Provider::Ollama,
            ollama: ProviderSettings::default(),
            online_providers: vec![ProviderSettings::opencode_go()],
            selected_online_provider_id: "opencode-go".into(),
            compaction_level: CompactionLevel::Balanced,
        }
    }
}

impl ResearchSettings {
    fn active_online_provider(&self) -> &ProviderSettings {
        self.online_providers
            .iter()
            .find(|provider| provider.id == self.selected_online_provider_id)
            .or_else(|| self.online_providers.first())
            .unwrap_or_else(|| unreachable!("ResearchSettings always has an online provider"))
    }

    fn active_online_provider_mut(&mut self) -> &mut ProviderSettings {
        if !self
            .online_providers
            .iter()
            .any(|provider| provider.id == self.selected_online_provider_id)
        {
            if let Some(first) = self.online_providers.first() {
                self.selected_online_provider_id = first.id.clone();
            }
        }
        self.online_providers
            .iter_mut()
            .find(|provider| provider.id == self.selected_online_provider_id)
            .unwrap_or_else(|| unreachable!("ResearchSettings always has an online provider"))
    }

    fn online_provider(&self, id: &str) -> Option<&ProviderSettings> {
        self.online_providers
            .iter()
            .find(|provider| provider.id == id)
    }

    fn online_provider_mut(&mut self, id: &str) -> Option<&mut ProviderSettings> {
        self.online_providers
            .iter_mut()
            .find(|provider| provider.id == id)
    }

    fn provider(&self, provider: Provider) -> &ProviderSettings {
        match provider {
            Provider::Ollama => &self.ollama,
            Provider::OpenAi => self.active_online_provider(),
        }
    }

    fn provider_mut(&mut self, provider: Provider) -> &mut ProviderSettings {
        match provider {
            Provider::Ollama => &mut self.ollama,
            Provider::OpenAi => self.active_online_provider_mut(),
        }
    }
}

fn endpoint_hint(provider: Provider, cx: &App) -> &'static str {
    tr(
        cx,
        if provider == Provider::OpenAi {
            "The online provider receives prompts, conversation, attachments, and note excerpts."
        } else {
            "The configured Ollama endpoint receives prompts, conversation, attachments, and note excerpts."
        },
    )
}

mod model_config;
use model_config::{model_picker, model_settings};

fn provider_label(provider: Provider) -> &'static str {
    provider.label()
}

fn compaction_level_label(level: CompactionLevel, cx: &App) -> String {
    tr(
        cx,
        match level {
            CompactionLevel::Off => "Off",
            CompactionLevel::Light => "Light",
            CompactionLevel::Balanced => "Balanced",
            CompactionLevel::Aggressive => "Aggressive",
        },
    )
    .to_owned()
}

fn provider_from_label(label: &str) -> Option<Provider> {
    matches!(label, "Ollama (local)" | "Ollama (lokal)").then_some(Provider::Ollama)
}

fn provider_settings_mut_by_id<'a>(
    settings: &'a mut ResearchSettings,
    provider_id: &str,
) -> Option<&'a mut ProviderSettings> {
    if provider_id == "ollama" {
        Some(&mut settings.ollama)
    } else {
        settings.online_provider_mut(provider_id)
    }
}

fn next_online_provider_id() -> String {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let sequence = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("online-{timestamp:x}-{sequence:x}")
}

fn new_research_session_id() -> String {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let sequence = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("ses_{:x}_{timestamp:x}_{sequence:x}", std::process::id())
}

fn load_research_settings(services: &Services) -> ResearchSettings {
    let persisted = calmmd_core::kv::read(&services.context, RESEARCH_SETTINGS_KEY)
        .ok()
        .flatten();
    let mut settings = persisted
        .as_deref()
        .and_then(|value| serde_json::from_str::<ResearchSettings>(value).ok())
        .unwrap_or_default();

    if let Some(serialized) = persisted.as_deref() {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(serialized) {
            if value.get("online_providers").is_none() {
                if let Some(legacy) = value.get("online") {
                    if let Ok(mut legacy) =
                        serde_json::from_value::<ProviderSettings>(legacy.clone())
                    {
                        let customized = legacy.base_url != "https://api.openai.com/v1"
                            || legacy.selected_model != "gpt-4.1-mini"
                            || !legacy.model_profiles.is_empty()
                            || settings.provider == Provider::OpenAi
                            || calmmd_core::kv::read(
                                &services.context,
                                "gpui/research-secret-online",
                            )
                            .ok()
                            .flatten()
                            .is_some();
                        if customized {
                            legacy.id = "online".into();
                            legacy.name = "Online provider".into();
                            legacy.models_endpoint.clear();
                            legacy.requires_session_id = false;
                            settings.online_providers.push(legacy);
                            if settings.provider == Provider::OpenAi {
                                settings.selected_online_provider_id = "online".into();
                            }
                        }
                    }
                }
            }
        }
    }

    if settings.online_providers.is_empty() {
        settings
            .online_providers
            .push(ProviderSettings::opencode_go());
        settings.selected_online_provider_id = "opencode-go".into();
    } else if settings
        .online_provider(&settings.selected_online_provider_id)
        .is_none()
    {
        settings.selected_online_provider_id = settings.online_providers[0].id.clone();
    }

    if persisted.is_none() {
        let env_provider = std::env::var("CALMMD_RESEARCH_PROVIDER")
            .unwrap_or_default()
            .to_lowercase();
        settings.provider = match env_provider.as_str() {
            "openai" | "online" => Provider::OpenAi,
            _ => Provider::Ollama,
        };
        if let Ok(endpoint) = std::env::var("OLLAMA_API_BASE_URL") {
            settings.ollama.base_url = endpoint;
        }
        let openai_base_url = std::env::var("OPENAI_BASE_URL").ok();
        let openai_api_key = std::env::var("OPENAI_API_KEY").ok();
        if matches!(env_provider.as_str(), "openai" | "online")
            || openai_base_url.is_some()
            || openai_api_key.is_some()
        {
            if settings.online_provider("online").is_none() {
                settings
                    .online_providers
                    .push(ProviderSettings::online("OpenAI Compatible", "online"));
            }
            if let Some(provider) = settings.online_provider_mut("online") {
                if let Some(endpoint) = openai_base_url {
                    provider.base_url = endpoint;
                }
            }
            if matches!(env_provider.as_str(), "openai" | "online") {
                settings.selected_online_provider_id = "online".into();
            }
        }
        if let Ok(model) = std::env::var("CALMMD_RESEARCH_MODEL") {
            settings.provider_mut(settings.provider).selected_model = model;
        }
    }

    settings.ollama.api_key = load_provider_secret(services, "ollama")
        .or_else(|| std::env::var("OLLAMA_API_KEY").ok())
        .unwrap_or_default();
    for provider in &mut settings.online_providers {
        let environment_key = match provider.id.as_str() {
            "online" => std::env::var("OPENAI_API_KEY").ok(),
            "opencode-go" => std::env::var("OPENCODE_API_KEY").ok(),
            _ => None,
        };
        provider.api_key = load_provider_secret(services, &provider.id)
            .or(environment_key)
            .unwrap_or_default();
    }
    settings
}

fn persist_research_settings(
    services: &Services,
    settings: &ResearchSettings,
) -> Result<(), String> {
    let serialized = serde_json::to_string_pretty(settings).map_err(|error| error.to_string())?;
    calmmd_core::kv::write(&services.context, RESEARCH_SETTINGS_KEY, &serialized)
}

fn provider_secret_key(provider_id: &str) -> String {
    format!("gpui/research-secret-{provider_id}")
}

fn load_provider_secret(services: &Services, provider_id: &str) -> Option<String> {
    let key = provider_secret_key(provider_id);
    let protected = calmmd_core::kv::read(&services.context, &key)
        .ok()
        .flatten()?;
    #[cfg(windows)]
    {
        let bytes = hex_decode(&protected)?;
        return dpapi_unprotect(&bytes).ok();
    }
    #[cfg(not(windows))]
    {
        let _ = protected;
        None
    }
}

fn save_provider_secret(
    services: &Services,
    provider_id: &str,
    api_key: &str,
) -> Result<bool, String> {
    let key = provider_secret_key(provider_id);
    if api_key.is_empty() {
        calmmd_core::kv::delete(&services.context, &key)?;
        return Ok(true);
    }
    #[cfg(windows)]
    {
        let protected = dpapi_protect(api_key.as_bytes())?;
        calmmd_core::kv::write(&services.context, &key, &hex_encode(&protected))?;
        Ok(true)
    }
    #[cfg(not(windows))]
    {
        let _ = (key, api_key);
        Ok(false)
    }
}

#[cfg(windows)]
fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: plaintext.len() as u32,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let succeeded = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if succeeded == 0 {
        return Err("Windows could not protect the API key with DPAPI.".into());
    }
    let protected =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe { LocalFree(output.pbData.cast()) };
    Ok(protected)
}

#[cfg(windows)]
fn dpapi_unprotect(ciphertext: &[u8]) -> Result<String, String> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: ciphertext.len() as u32,
        pbData: ciphertext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let succeeded = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if succeeded == 0 {
        return Err("Windows could not unlock the stored API key.".into());
    }
    let plaintext =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe { LocalFree(output.pbData.cast()) };
    String::from_utf8(plaintext).map_err(|error| error.to_string())
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

fn hex_decode(value: &str) -> Option<Vec<u8>> {
    if value.len() % 2 != 0 {
        return None;
    }
    value
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let high = (pair[0] as char).to_digit(16)? as u8;
            let low = (pair[1] as char).to_digit(16)? as u8;
            Some((high << 4) | low)
        })
        .collect()
}

fn initial_model_catalog(provider: Provider, settings: &ResearchSettings) -> Vec<String> {
    let profile = settings.provider(provider);
    let mut models = profile.model_catalog.clone();

    models.push(profile.selected_model.clone());
    dedupe_models(&mut models);
    models
}

async fn discover_models(profile: &ProviderSettings) -> Result<Vec<String>, String> {
    if profile.id == "ollama" {
        ollama::OllamaConfig::new()
            .with_base_url(profile.base_url.clone())
            .with_api_key(profile.api_key.clone())
            .client()
            .list_models()
            .await
            .map(|models| models.into_iter().map(|model| model.id).collect())
            .map_err(|e| e.to_string())
    } else {
        fetch_online_models(profile).await
    }
}

async fn fetch_online_models(profile: &ProviderSettings) -> Result<Vec<String>, String> {
    if !profile.models_endpoint.trim().is_empty() {
        let client = rig_reqwest::reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .user_agent(concat!("CalmMD/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| error.to_string())?;
        let mut request = client.get(profile.models_endpoint.trim());
        if !profile.api_key.trim().is_empty() {
            request = request.bearer_auth(profile.api_key.trim());
        }
        let response = request.send().await.map_err(|error| error.to_string())?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(format!(
                "Model list returned HTTP {status}: {}",
                body.chars().take(500).collect::<String>()
            ));
        }
        let value = response
            .json::<serde_json::Value>()
            .await
            .map_err(|error| error.to_string())?;
        let mut models = Vec::new();
        if let Some(items) = value.get("data").and_then(serde_json::Value::as_array) {
            models.extend(items.iter().filter_map(|item| {
                item.get("id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            }));
        }
        if let Some(items) = value.get("models").and_then(serde_json::Value::as_array) {
            models.extend(items.iter().filter_map(|item| {
                item.get("id")
                    .or_else(|| item.get("name"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            }));
        }
        if models.is_empty() {
            return Err("The model list response did not contain model IDs.".into());
        }
        return Ok(models);
    }

    if profile.api_key.trim().is_empty() {
        return Err("Set an API key to load the online model list.".into());
    }
    rig_core::providers::openai::OpenAIConfig::new(profile.api_key.clone())
        .with_base_url(profile.base_url.clone())
        .client()
        .list_models()
        .await
        .map(|models| models.into_iter().map(|model| model.id).collect())
        .map_err(|error| error.to_string())
}

fn dedupe_models(models: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    models.retain(|model| !model.trim().is_empty() && seen.insert(model.clone()));
    models.sort_by_key(|model| model.to_lowercase());
}

fn provider_items(settings: &ResearchSettings, cx: &App) -> Vec<String> {
    let mut items = vec![tr(cx, provider_label(Provider::Ollama)).to_owned()];
    items.extend(
        settings
            .online_providers
            .iter()
            .map(|provider| provider.name.clone()),
    );
    items.push(tr(cx, "+ Add online provider…").to_owned());
    items.push(tr(cx, PROVIDER_SETTINGS_OPTION).to_owned());
    items
}

fn selected_provider_label(settings: &ResearchSettings, provider: Provider, cx: &App) -> String {
    match provider {
        Provider::Ollama => tr(cx, provider_label(Provider::Ollama)).to_owned(),
        Provider::OpenAi => settings.active_online_provider().name.clone(),
    }
}

fn open_provider_settings(
    panel: Entity<ResearchPanel>,
    provider_id: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let is_new = provider_id.is_none();
    let provider_id = provider_id.unwrap_or_else(next_online_provider_id);
    let current = {
        let settings = &panel.read(cx).settings;
        if provider_id == "ollama" {
            Some(settings.ollama.clone())
        } else {
            settings.online_provider(&provider_id).cloned()
        }
    };
    let profile =
        current.unwrap_or_else(|| ProviderSettings::online("Online provider", provider_id.clone()));
    let provider_name = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(profile.name.clone())
            .placeholder(tr(cx, "Provider name"))
    });
    let endpoint = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(profile.base_url.clone())
            .placeholder(tr(cx, "Provider endpoint URL"))
    });
    let models_endpoint = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(profile.models_endpoint.clone())
            .placeholder(tr(cx, "Optional model list URL"))
    });
    let api_key = cx.new(|cx| {
        InputState::new(window, cx).masked(true).placeholder(tr(
            cx,
            if profile.api_key.is_empty() {
                "Enter API key"
            } else {
                "Leave blank to keep the saved key"
            },
        ))
    });
    let clear_key = Rc::new(Cell::new(false));
    let require_session_id = Rc::new(Cell::new(profile.requires_session_id));
    let show_auth = Rc::new(Cell::new(!profile.api_key.is_empty()));
    let settings_error = Rc::new(RefCell::new(None::<String>));
    let discovered = Rc::new(RefCell::new(None::<(String, String, Vec<String>)>));
    let refresh_status = Rc::new(RefCell::new(String::new()));
    let refreshing = Rc::new(Cell::new(false));
    window.open_dialog(cx, move |dialog, _, cx| {
        let clear_key_button = clear_key.clone();
        let clear_key_label = clear_key.clone();
        let session_toggle = require_session_id.clone();
        let session_label = require_session_id.clone();
        let key_persistence = if cfg!(windows) {
            tr(cx, "API keys are protected with Windows DPAPI on this device.")
        } else {
            tr(cx, "API keys stay in memory for this session on this platform.")
        };
        let mut body = div()
            .v_flex()
            .gap_3()
            .w_full()
            .child(Label::new(if provider_id == "ollama" {
                tr(cx, provider_label(Provider::Ollama)).to_owned()
            } else {
                profile.name.clone()
            }));
        if provider_id != "ollama" {
            body = body
                .child(Label::new(tr(cx, "Provider name")))
                .child(Input::new(&provider_name));
        }
        body = body
            .child(Label::new(tr(cx, "Endpoint URL")))
            .child(Input::new(&endpoint))
            .when(provider_id != "ollama", |body| {
                body.child(Label::new(tr(cx, "Model list URL (optional)")))
                    .child(Input::new(&models_endpoint))
            })
            ;
        if provider_id == "ollama" {
            let toggle = show_auth.clone();
            body = body.child(Button::new("ollama-auth").label(tr(cx,"Endpoint authentication")).compact().ghost()
                .icon(if toggle.get(){IconName::ChevronDown}else{IconName::ChevronRight})
                .on_click(move |_,window,_|{toggle.set(!toggle.get());window.refresh();}));
        }
        if provider_id != "ollama" || show_auth.get() {
            body = body.child(Label::new(tr(cx, "API key")))
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&api_key)))
                    .child(
                        Button::new("research-clear-api-key")
                            .label(if clear_key_label.get() {
                                tr(cx, "Keep key")
                            } else {
                                tr(cx, "Clear key")
                            })
                            .ghost()
                            .compact()
                            .on_click(move |_, window, _cx| {
                                clear_key_button.set(!clear_key_button.get());
                                window.refresh();
                            }),
                    ),
            );
        body=body.child(Label::new(key_persistence).text_sm());
        }
        if provider_id == "opencode-go" {
            body = body.child(
                Label::new(tr(cx, "Paste your OpenCode Go API key from the OpenCode Console."))
                    .text_sm(),
            );
        }

        if provider_id != "ollama" {
            body = body.child(
                Button::new("research-provider-session-id")
                    .label(format!(
                        "{}: {}",
                        tr(cx, "OpenCode session header"),
                        if session_label.get() {
                            tr(cx, "On")
                        } else {
                            tr(cx, "Off")
                        }
                    ))
                    .toggled(session_label.get())
                    .ghost()
                    .compact()
                    .on_click(move |_, window, _cx| {
                        session_toggle.set(!session_toggle.get());
                        window.refresh();
                    }),
            );
        }
        let (url,list_url,key,clear)=(endpoint.clone(),models_endpoint.clone(),api_key.clone(),clear_key.clone());
        let (catalog,feedback,busy)=(discovered.clone(),refresh_status.clone(),refreshing.clone());
        let original=profile.clone();
        let runtime=panel.read(cx).services.runtime_handle().clone();
        body=body.child(Button::new("provider-refresh").icon(IconName::RefreshCw).label(tr(cx,"Refresh model list"))
            .disabled(refreshing.get()).on_click(move |_,window,cx|{
                let mut draft=original.clone();
                draft.base_url=url.read(cx).value().trim().to_owned();
                draft.models_endpoint=list_url.read(cx).value().trim().to_owned();
                let entered=key.read(cx).value();
                if clear.get() || !entered.trim().is_empty(){draft.api_key=entered.trim().into();}
                else if draft.base_url!=original.base_url || draft.models_endpoint!=original.models_endpoint {
                    draft.api_key.clear();
                }
                let endpoint=draft.base_url.clone(); let list=draft.models_endpoint.clone();
                busy.set(true);*feedback.borrow_mut()=tr(cx,"Finding available models…").into();window.refresh();
                let job=runtime.spawn(async move {discover_models(&draft).await});
                let (catalog,feedback,busy)=(catalog.clone(),feedback.clone(),busy.clone());
                let handle=window.window_handle();
                cx.spawn(async move |cx|{
                    let result=job.await.map_err(|e|e.to_string()).and_then(|r|r);
                    let _=handle.update(cx,|_,window,cx|{
                        busy.set(false);
                        match result {Ok(models)=>{*feedback.borrow_mut()=format!("{}: {}",tr(cx,"Available models"),models.len());
                            *catalog.borrow_mut()=Some((endpoint,list,models));}
                            Err(e)=>*feedback.borrow_mut()=e}
                        window.refresh();
                    });
                }).detach();
            }));
        if !refresh_status.borrow().is_empty(){body=body.child(Label::new(refresh_status.borrow().clone()));}
        let save_catalog=discovered.clone();
        if let Some(error) = settings_error.borrow().as_ref() {
            body = body.child(Label::new(error.clone()));
        }
        let save_panel = panel.clone();
        let save_provider_name = provider_name.clone();
        let save_endpoint = endpoint.clone();
        let save_models_endpoint = models_endpoint.clone();
        let save_api_key = api_key.clone();
        let clear_key = clear_key.clone();
        let require_session_id = require_session_id.clone();
        let save_provider_id = provider_id.clone();
        let save_is_new = is_new;
        let save_error = settings_error.clone();
        dialog
            .title(if is_new {
                tr(cx, "Add Online Provider")
            } else {
                tr(cx, if provider_id=="ollama" {"Ollama connection"} else {"Online provider settings"})
            })
            .w(px(520.)).child(div().id("connection-fields").max_h(px(440.)).overflow_y_scroll().child(body))
            .footer(
                div()
                    .h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("research-settings-cancel")
                            .label(tr(cx, "Cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("research-settings-save")
                            .label(if is_new {
                                tr(cx, "Add Provider")
                            } else {
                                tr(cx, "Save Settings")
                            })
                            .primary()
                            .on_click(move |_, window, cx| {
                                let provider_name = save_provider_name.read(cx).value().trim().to_owned();
                                let endpoint = save_endpoint.read(cx).value().trim().to_owned();
                                let models_endpoint = save_models_endpoint.read(cx).value().trim().to_owned();
                                let api_key = save_api_key.read(cx).value().trim().to_owned();
                                if !(endpoint.starts_with("http://")
                                    || endpoint.starts_with("https://"))
                                    || (!models_endpoint.is_empty()
                                        && !(models_endpoint.starts_with("http://")
                                            || models_endpoint.starts_with("https://")))
                                {
                                    *save_error.borrow_mut() = Some(tr(cx, "Enter a valid HTTP or HTTPS endpoint.").to_owned());
                                    window.refresh();
                                    return;
                                }
                                if save_provider_id != "ollama" && provider_name.is_empty() {
                                    *save_error.borrow_mut() = Some(tr(cx, "Enter a provider name.").to_owned());
                                    window.refresh();
                                    return;
                                }
                                let reserved_name = provider_name.eq_ignore_ascii_case(tr(
                                    cx,
                                    provider_label(Provider::Ollama),
                                )) || provider_name.eq_ignore_ascii_case(tr(
                                    cx,
                                    "+ Add online provider…",
                                )) || provider_name.eq_ignore_ascii_case(tr(
                                    cx,
                                    PROVIDER_SETTINGS_OPTION,
                                ));
                                if save_provider_id != "ollama" && reserved_name {
                                    *save_error.borrow_mut() = Some(tr(cx, "That provider name is reserved for a menu command.").to_owned());
                                    window.refresh();
                                    return;
                                }
                                if save_provider_id != "ollama"
                                    && save_panel.read(cx).settings.online_providers.iter().any(|existing| {
                                        existing.id != save_provider_id
                                            && existing.name.eq_ignore_ascii_case(&provider_name)
                                    })
                                {
                                    *save_error.borrow_mut() = Some(tr(cx, "Provider names must be unique.").to_owned());
                                    window.refresh();
                                    return;
                                }

                                let current_secret = {
                                    let settings = &save_panel.read(cx).settings;
                                    if save_provider_id == "ollama" {
                                        settings.ollama.api_key.clone()
                                    } else {
                                        settings.online_provider(&save_provider_id)
                                            .map(|profile| profile.api_key.clone())
                                            .unwrap_or_default()
                                    }
                                };
                                let new_secret = if clear_key.get() {
                                    Some(String::new())
                                } else if !api_key.is_empty() {
                                    Some(api_key)
                                } else {
                                    None
                                };
                                let services = save_panel.read(cx).services.clone();
                                let secret_saved = match new_secret.as_deref() {
                                    Some(secret) => match save_provider_secret(&services, &save_provider_id, secret) {
                                        Ok(persisted) => persisted,
                                        Err(error) => {
                                            *save_error.borrow_mut() = Some(error);
                                            window.refresh();
                                            return;
                                        }
                                    },
                                    None => cfg!(windows) || current_secret.is_empty(),
                                };
                                let result = save_panel.update(cx, |panel, cx| {
                                    if save_is_new {
                                        panel.cancel_load();
                                        panel.settings.online_providers.push(ProviderSettings::online(
                                            provider_name.clone(),
                                            save_provider_id.clone(),
                                        ));
                                        panel.settings.selected_online_provider_id = save_provider_id.clone();
                                        panel.provider = Provider::OpenAi;
                                        panel.settings.provider = Provider::OpenAi;
                                    }
                                    let profile = provider_settings_mut_by_id(
                                        &mut panel.settings,
                                        &save_provider_id,
                                    )
                                    .ok_or_else(|| tr(cx, "The selected provider no longer exists.").to_owned())?;
                                    profile.name = if save_provider_id == "ollama" {
                                        tr(cx, provider_label(Provider::Ollama)).to_owned()
                                    } else {
                                        provider_name
                                    };
                                    if endpoint!=profile.base_url || models_endpoint!=profile.models_endpoint { profile.model_catalog.clear(); }
                                    if let Some((url,list,models))=save_catalog.borrow().as_ref() {
                                        if *url==endpoint && *list==models_endpoint {profile.model_catalog=models.clone();}
                                    }
                                    profile.base_url = endpoint;
                                    profile.models_endpoint = models_endpoint;
                                    profile.requires_session_id = require_session_id.get();

                                    if let Some(secret) = new_secret {
                                        profile.api_key = secret;
                                    }
                                    persist_research_settings(&panel.services, &panel.settings)?;
                                    Ok(())
                                });
                                match result {
                                    Ok(()) => {
                                        save_error.borrow_mut().take();
                                        let _ = save_panel.update(cx, |panel, cx| {
                                            let items = provider_items(&panel.settings, cx);
                                            let selected = selected_provider_label(
                                                &panel.settings,
                                                panel.provider,
                                                cx,
                                            );
                                            panel.provider_select.update(cx, |select, cx| {
                                                select.set_items(items, window, cx);
                                                select.set_selected_value(&selected, window, cx);
                                            });
                                            panel.model_catalog = initial_model_catalog(
                                                panel.provider,
                                                &panel.settings,
                                            );
                                            panel.composer.update(cx,|input,cx|input.set_placeholder(endpoint_hint(panel.provider,cx),window,cx));
                                            panel.set_status(
                                                if secret_saved {
                                                    tr(cx, "Research settings saved.").to_owned()
                                                } else {
                                                    tr(cx, "Settings saved; the API key will be kept for this session only.").to_owned()
                                                },
                                                cx,
                                            );
                                            panel.refresh_models(window, cx);
                                            cx.notify();
                                        });
                                        window.close_dialog(cx);
                                    }
                                    Err(error) => {
                                        *save_error.borrow_mut() = Some(error);
                                        window.refresh();
                                    }
                                }
                            }),
                    ),
            )
    });
}

struct Message {
    role: &'static str,
    text: String,
    attachment: Option<(String, String)>,
}

#[derive(Clone, Debug)]
enum AttachmentContent {
    Text(String),
    Png(Vec<u8>),
}

#[derive(Clone, Debug)]
struct Attachment {
    name: String,
    content: AttachmentContent,
}

impl Attachment {
    fn size_bytes(&self) -> usize {
        match &self.content {
            AttachmentContent::Text(text) => text.len(),
            AttachmentContent::Png(bytes) => bytes.len(),
        }
    }
}

fn image_to_lossless_png(image: &gpui_kit::Image) -> Result<Vec<u8>, String> {
    let decoded = image::load_from_memory(&image.bytes)
        .map_err(|error| format!("Could not read the pasted image: {error}"))?;
    let mut output = std::io::Cursor::new(Vec::new());
    decoded
        .write_to(&mut output, image::ImageFormat::Png)
        .map_err(|error| format!("Could not convert the pasted image to PNG: {error}"))?;
    Ok(output.into_inner())
}

pub(super) struct ResearchPanel {
    state: Entity<WorkspaceState>,
    services: Arc<Services>,
    platform: Arc<dyn Platform>,
    composer: Entity<TextareaState>,
    provider_select: Entity<SelectState<Vec<String>>>,
    load_request: Option<tokio::task::AbortHandle>,
    loading_model: Option<(String, std::time::Instant)>,
    load_generation: u64,
    catalog_generation: u64,
    session_id: String,
    provider: Provider,
    settings: ResearchSettings,
    model_catalog: Vec<String>,
    messages: Vec<Message>,
    history_summary: Option<CompactionSummary>,
    compacted_messages: usize,
    attachments: Vec<Attachment>,
    activity: Vec<String>,
    status: Option<String>,
    status_generation: u64,
    model_progress: Option<ModelFetchProgress>,
    busy: bool,
    saving: bool,
    allow_new_notes: bool,
    run: Option<tokio::task::JoinHandle<()>>,
    _provider_subscription: gpui_kit::Subscription,
    _composer_subscription: gpui_kit::Subscription,
}

impl Drop for ResearchPanel {
    fn drop(&mut self) {
        self.cancel_load();
        if let Some(run) = self.run.take() {
            run.abort();
        }
    }
}

impl ResearchPanel {
    pub(super) fn working(&self) -> bool {
        self.busy || self.saving
    }

    pub(super) fn new(
        state: Entity<WorkspaceState>,
        services: Arc<Services>,
        platform: Arc<dyn Platform>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = load_research_settings(&services);
        let provider = settings.provider;
        let provider_items = provider_items(&settings, cx);
        let selected_provider = selected_provider_label(&settings, provider, cx);
        let provider_index = provider_items
            .iter()
            .position(|value| value == &selected_provider);
        let provider_select = cx.new(|cx| {
            SelectState::new(
                provider_items,
                provider_index.map(|index| IndexPath::default().row(index)),
                window,
                cx,
            )
        });
        let model_catalog = initial_model_catalog(provider, &settings);
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(endpoint_hint(provider, cx))
                .submit_on_enter(true)
                .default_value("")
        });
        let panel = cx.entity().downgrade();
        let composer_handle = window.window_handle();
        let composer_subscription = cx.subscribe(&composer, move |_, _, event: &InputEvent, cx| {
            if !matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                return;
            }
            let panel = panel.clone();
            after_window_action(cx, composer_handle, move |window, cx| {
                if let Some(panel) = panel.upgrade() {
                    panel.update(cx, |panel, cx| panel.start_run(window, cx));
                }
            });
        });
        let panel = cx.entity().downgrade();
        let provider_select_weak = provider_select.downgrade();
        let provider_handle = window.window_handle();
        let provider_subscription = cx.subscribe(
            &provider_select,
            move |_, _, event: &SelectEvent<Vec<String>>, cx| {
                let SelectEvent::Confirm(Some(selection)) = event else {
                    return;
                };
                let selection = selection.clone();
                let panel = panel.clone();
                let selector = provider_select_weak.clone();
                after_window_action(cx, provider_handle, move |window, cx| {
                    let Some(panel) = panel.upgrade() else { return };
                    if selection == PROVIDER_SETTINGS_OPTION
                        || selection == tr(cx, PROVIDER_SETTINGS_OPTION)
                    {
                        let (provider, provider_id) = {
                            let panel = panel.read(cx);
                            let provider_id = if panel.provider == Provider::Ollama {
                                "ollama".to_owned()
                            } else {
                                panel.settings.selected_online_provider_id.clone()
                            };
                            (panel.provider, provider_id)
                        };
                        if let Some(selector) = selector.upgrade() {
                            let panel = panel.read(cx);
                            let label = selected_provider_label(&panel.settings, provider, cx);
                            selector.update(cx, |select, cx| {
                                select.set_selected_value(&label, window, cx)
                            });
                        }
                        open_provider_settings(panel, Some(provider_id), window, cx);
                        return;
                    }
                    if selection == tr(cx, "+ Add online provider…") {
                        if let Some(selector) = selector.upgrade() {
                            let panel_read = panel.read(cx);
                            let label = selected_provider_label(
                                &panel_read.settings,
                                panel_read.provider,
                                cx,
                            );
                            selector.update(cx, |select, cx| {
                                select.set_selected_value(&label, window, cx)
                            });
                        }
                        open_provider_settings(panel, None, window, cx);
                        return;
                    }
                    if let Some(provider) = provider_from_label(&selection) {
                        panel.update(cx, |panel, cx| {
                            panel.choose_provider(provider, None, window, cx)
                        });
                        return;
                    }
                    let online_id = panel
                        .read(cx)
                        .settings
                        .online_providers
                        .iter()
                        .find(|profile| profile.name == selection)
                        .map(|profile| profile.id.clone());
                    if let Some(online_id) = online_id {
                        panel.update(cx, |panel, cx| {
                            panel.choose_provider(Provider::OpenAi, Some(&online_id), window, cx)
                        });
                    }
                });
            },
        );
        let research_panel = Self {
            state,
            services,
            platform,
            composer,
            provider_select,
            load_request: None,
            loading_model: None,
            load_generation: 0,
            catalog_generation: 0,
            session_id: new_research_session_id(),
            provider,
            settings,
            model_catalog,
            messages: Vec::new(),
            history_summary: None,
            compacted_messages: 0,
            attachments: Vec::new(),
            activity: Vec::new(),
            status: None,
            status_generation: 0,
            model_progress: None,
            busy: false,
            saving: false,
            allow_new_notes: false,
            run: None,
            _provider_subscription: provider_subscription,
            _composer_subscription: composer_subscription,
        };
        {
            let entity = cx.entity();
            let handle = window.window_handle();
            cx.spawn(async move |_, cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = entity.update(cx, |panel, cx| panel.refresh_models(window, cx));
                });
            })
            .detach();
        }
        research_panel
    }

    fn choose_provider(
        &mut self,
        provider: Provider,
        online_provider_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if provider == Provider::OpenAi {
            if let Some(id) = online_provider_id {
                if self.settings.online_provider(id).is_none() {
                    return;
                }
                self.settings.selected_online_provider_id = id.to_owned();
            }
        }
        self.provider = provider;
        self.settings.provider = provider;
        self.cancel_load();
        self.composer.update(cx, |input, cx| {
            input.set_placeholder(endpoint_hint(provider, cx), window, cx)
        });
        self.model_catalog = initial_model_catalog(provider, &self.settings);
        let _ = persist_research_settings(&self.services, &self.settings);
        self.refresh_models(window, cx);
        if provider == Provider::Ollama {
            self.preload(cx);
        }
        cx.notify();
    }

    fn refresh_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let provider = self.provider;
        let provider_settings = self.settings.provider(provider).clone();
        let provider_id = if provider == Provider::Ollama {
            "ollama".to_owned()
        } else {
            provider_settings.id.clone()
        };
        self.catalog_generation = self.catalog_generation.wrapping_add(1);
        let generation = self.catalog_generation;
        let saved_models = provider_settings.model_catalog.clone();

        let runtime = self.services.runtime_handle().clone();
        let panel = cx.entity();
        let handle = window.window_handle();
        self.set_status(tr(cx, "Finding available models…").to_owned(), cx);
        let request = runtime.spawn(async move {
            let remote_models = discover_models(&provider_settings).await;
            (remote_models, saved_models)
        });
        cx.spawn(async move |_, cx| {
            let result = request.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = panel.update(cx, |panel, cx| {
                    let current_provider_id = if panel.provider == Provider::Ollama {
                        "ollama"
                    } else {
                        panel.settings.selected_online_provider_id.as_str()
                    };
                    if panel.catalog_generation != generation
                        || panel.provider != provider
                        || current_provider_id != provider_id
                    {
                        return;
                    }
                    let (remote_models, saved_models) = match result {
                        Ok(value) => value,
                        Err(error) => {
                            panel.set_status(error.to_string(), cx);
                            cx.notify();
                            return;
                        }
                    };
                    let remote_error = remote_models.as_ref().err().cloned();
                    let mut catalog = remote_models.unwrap_or_default();
                    if remote_error.is_some() {
                        catalog.extend(saved_models);
                    }

                    let selected = panel.settings.provider(provider).selected_model.clone();
                    if !selected.is_empty() {
                        catalog.push(selected.clone());
                    }
                    dedupe_models(&mut catalog);
                    if catalog.is_empty() {
                        panel.set_status(
                            tr(cx, "No models were found at this endpoint.").to_owned(),
                            cx,
                        );
                        cx.notify();
                        return;
                    }
                    panel.model_catalog = catalog;
                    if let Some(profile) =
                        provider_settings_mut_by_id(&mut panel.settings, &provider_id)
                    {
                        profile.model_catalog = panel.model_catalog.clone();
                    }
                    panel.set_status(
                        match remote_error {
                            Some(error) => format!(
                                "{}: {error}",
                                tr(cx, "Provider list unavailable; showing saved models")
                            ),
                            None => tr(cx, "Model list refreshed.").to_owned(),
                        },
                        cx,
                    );
                    let _ = persist_research_settings(&panel.services, &panel.settings);
                    cx.notify();
                });
                window.refresh();
            });
        })
        .detach();
    }

    fn start_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let typed_prompt = self.composer.read(cx).value().trim().to_owned();
        if typed_prompt.is_empty() {
            return;
        }
        let model_name = self.settings.provider(self.provider).selected_model.clone();
        if model_name.is_empty() {
            self.set_status(tr(cx, "Enter a model name.").to_owned(), cx);
            cx.notify();
            return;
        }
        let prompt_attachment = if typed_prompt.chars().count() > 2_000 {
            let number = self
                .messages
                .iter()
                .filter(|message| message.attachment.is_some())
                .count()
                + 1;
            Some((format!("Pasted message {number}.md"), typed_prompt.clone()))
        } else {
            None
        };
        let prompt = prompt_attachment
            .as_ref()
            .map(|(name, _)| format!("Please respond to my attached message, {name}."))
            .unwrap_or_else(|| typed_prompt.clone());
        let provider_settings = self.settings.provider(self.provider).clone();
        let model_profile = provider_settings
            .model_profiles
            .get(&model_name)
            .copied()
            .unwrap_or_default();
        let provider_options = ProviderOptions {
            base_url: provider_settings.base_url,
            api_key: provider_settings.api_key,
            session_id: (self.provider == Provider::OpenAi
                && provider_settings.requires_session_id)
                .then(|| self.session_id.clone()),
            temperature: model_profile.temperature,
            top_p: model_profile.top_p,
            max_tokens: model_profile.max_tokens,
            compaction_level: model_profile
                .compaction
                .unwrap_or(self.settings.compaction_level),
            local: (self.provider == Provider::Ollama).then_some(model_profile.local),
            send_sampling: model_profile.send_sampling,
        };
        self.settings.provider_mut(self.provider).selected_model = model_name.clone();
        let _ = persist_research_settings(&self.services, &self.settings);

        let history = self
            .messages
            .iter()
            .skip(self.compacted_messages.min(self.messages.len()))
            .map(|message| {
                let text = message.attachment.as_ref().map_or_else(
                    || message.text.clone(),
                    |(name, content)| format!("Attached user message ({name}):\n{content}"),
                );
                (message.role.to_owned(), text)
            })
            .collect();
        let history_summary = self.history_summary.clone();
        let compacted_messages = self.compacted_messages;
        let attachments = self
            .attachments
            .iter()
            .filter_map(|attachment| match &attachment.content {
                AttachmentContent::Text(text) => Some((attachment.name.clone(), text.clone())),
                AttachmentContent::Png(_) => None,
            })
            .collect();
        let image_attachments = self
            .attachments
            .iter()
            .filter_map(|attachment| match &attachment.content {
                AttachmentContent::Png(bytes) => Some((attachment.name.clone(), bytes.clone())),
                AttachmentContent::Text(_) => None,
            })
            .collect();
        self.messages.push(Message {
            role: "user",
            text: prompt_attachment.as_ref().map_or_else(
                || typed_prompt.clone(),
                |(name, _)| format!("Attached message: {name}"),
            ),
            attachment: prompt_attachment.clone(),
        });
        self.messages.push(Message {
            role: "assistant",
            text: String::new(),
            attachment: None,
        });
        self.activity.clear();
        self.clear_status(cx);
        self.busy = true;

        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let run = research_agent::start(
            self.services.clone(),
            self.provider,
            provider_options,
            model_name,
            self.state.read(cx).window_label().to_owned(),
            history_summary,
            compacted_messages,
            history,
            attachments,
            image_attachments,
            prompt_attachment,
            prompt,
            self.allow_new_notes,
            sender,
        );
        self.run = Some(run);
        let panel = cx.entity();
        cx.spawn(async move |_, cx| {
            while let Some(event) = receiver.recv().await {
                let _ = panel.update(cx, |panel, cx| panel.apply_event(event, cx));
            }
        })
        .detach();
        self.composer
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.composer.read(cx).focus_handle(cx).focus(window, cx);
        window.refresh();
        cx.notify();
    }

    fn stop_run(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = self.run.take() {
            run.abort();
        }
        self.busy = false;
        self.set_status(
            tr(cx, "Stopped. Partial output is preserved.").to_owned(),
            cx,
        );
        cx.notify();
    }

    fn set_status(&mut self, message: String, cx: &mut Context<Self>) {
        self.status = Some(message);
        self.status_generation = self.status_generation.wrapping_add(1);
        let generation = self.status_generation;
        let panel = cx.entity().downgrade();
        let timer = cx
            .background_executor()
            .timer(std::time::Duration::from_secs(7));
        cx.spawn(async move |_, cx| {
            timer.await;
            if let Some(panel) = panel.upgrade() {
                let _ = panel.update(cx, |panel, cx| {
                    if panel.status_generation == generation {
                        panel.status = None;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn clear_status(&mut self, cx: &mut Context<Self>) {
        self.status = None;
        self.status_generation = self.status_generation.wrapping_add(1);
        cx.notify();
    }

    fn attach_active_document(&mut self, cx: &mut Context<Self>) {
        let attachment = {
            let state = self.state.read(cx);
            state.active_ref().cloned().map(|reference| {
                let name = match reference {
                    calmmd_core::core::document_ref::DocumentRef::File { path } => path,
                    calmmd_core::core::document_ref::DocumentRef::Library { note_id, .. } => {
                        format!(
                            "{note_id} (revision {})",
                            state.active_library_revision().unwrap_or_default()
                        )
                    }
                };
                (name, state.text().to_owned())
            })
        };
        if let Some((name, text)) = attachment {
            self.add_attachment(name, text, cx);
        } else {
            self.set_status(
                tr(cx, "Open a document before attaching it.").to_owned(),
                cx,
            );
            cx.notify();
        }
    }

    fn attach_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        for path in paths {
            let size = match std::fs::metadata(&path) {
                Ok(metadata) => metadata.len() as usize,
                Err(error) => {
                    self.set_status(format!("{}: {error}", path.display()), cx);
                    continue;
                }
            };
            if size > MAX_ATTACHMENT_BYTES {
                self.set_status(tr(cx, "Attachment exceeds the 1 MiB limit.").to_owned(), cx);
                continue;
            }
            match std::fs::read_to_string(&path) {
                Ok(text) => self.add_attachment(path.to_string_lossy().into_owned(), text, cx),
                Err(error) => self.set_status(format!("{}: {error}", path.display()), cx),
            }
        }
        cx.notify();
    }

    fn add_attachment(&mut self, name: String, text: String, cx: &mut Context<Self>) {
        let total_bytes = self.attachments.iter().fold(0usize, |total, item| {
            total.saturating_add(item.size_bytes())
        });
        if text.len() > MAX_ATTACHMENT_BYTES {
            self.set_status(tr(cx, "Attachment exceeds the 1 MiB limit.").to_owned(), cx);
        } else if self.attachments.len() >= MAX_ATTACHMENTS {
            self.set_status(
                tr(cx, "Remove an attachment before adding another.").to_owned(),
                cx,
            );
        } else if total_bytes.saturating_add(text.len()) > MAX_TOTAL_ATTACHMENT_BYTES {
            self.set_status(
                tr(cx, "Attachments exceed the 16 MiB total limit.").to_owned(),
                cx,
            );
        } else {
            self.attachments.push(Attachment {
                name,
                content: AttachmentContent::Text(text),
            });
            self.set_status(
                tr(
                    cx,
                    "Attachment added. It will be sent with the next request.",
                )
                .to_owned(),
                cx,
            );
        }
        cx.notify();
    }

    fn add_image_attachment(&mut self, name: String, bytes: Vec<u8>, cx: &mut Context<Self>) {
        let total_bytes = self.attachments.iter().fold(0usize, |total, item| {
            total.saturating_add(item.size_bytes())
        });
        let result = if bytes.len() > MAX_IMAGE_ATTACHMENT_BYTES {
            Err(tr(cx, "Image attachment exceeds the 8 MiB limit.").to_owned())
        } else if self.attachments.len() >= MAX_ATTACHMENTS {
            Err(tr(cx, "Remove an attachment before adding another.").to_owned())
        } else if total_bytes.saturating_add(bytes.len()) > MAX_TOTAL_ATTACHMENT_BYTES {
            Err(tr(cx, "Attachments exceed the 16 MiB total limit.").to_owned())
        } else {
            self.attachments.push(Attachment {
                name,
                content: AttachmentContent::Png(bytes),
            });
            Ok(())
        };
        match result {
            Ok(()) => self.set_status(tr(cx, "Lossless PNG image attached.").to_owned(), cx),
            Err(message) => self.set_status(message, cx),
        }
        cx.notify();
    }

    fn remove_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attachments.len() {
            self.attachments.remove(index);
            cx.notify();
        }
    }

    fn apply_event(&mut self, event: AgentEvent, cx: &mut Context<Self>) {
        match event {
            AgentEvent::CompactionStarted => {
                self.set_status(tr(cx, "Compacting earlier conversation…").to_owned(), cx);
            }
            AgentEvent::CompactionUpdated {
                summary,
                compacted_messages,
            } => {
                self.history_summary = Some(summary);
                self.compacted_messages = compacted_messages;
                self.set_status(
                    tr(cx, "Full conversation remains visible in the transcript.").to_owned(),
                    cx,
                );
            }
            AgentEvent::RunHistoryCompacted => {
                self.set_status(
                    tr(cx, "Agent context compacted; continuing research.").to_owned(),
                    cx,
                );
            }
            AgentEvent::Text(delta) => {
                if let Some(message) = self.messages.last_mut() {
                    if message.role == "assistant" {
                        message.text.push_str(&delta);
                    }
                }
            }
            AgentEvent::ToolStarted(name) => {
                self.push_activity(format!("{} {name}", tr(cx, "Using tool:")));
            }
            AgentEvent::ToolFinished(name) => {
                self.push_activity(format!("{} {name}", tr(cx, "Finished tool:")));
            }
            AgentEvent::ModelProgress(progress) => {
                self.set_status(
                    format!("{} {progress}", tr(cx, "Fetching OKFGraph model:")),
                    cx,
                );
            }
            AgentEvent::Finished(result) => {
                self.run = None;
                self.busy = false;
                self.activity.clear();
                match result {
                    Ok(()) => self.set_status(tr(cx, "Research complete").to_owned(), cx),
                    Err(error) => self.set_status(crate::locale::message(cx, &error), cx),
                }
            }
        }
        cx.notify();
    }

    fn push_activity(&mut self, line: String) {
        self.activity.push(line);
        if self.activity.len() > MAX_ACTIVITY_LINES {
            self.activity
                .drain(..self.activity.len() - MAX_ACTIVITY_LINES);
        }
    }

    fn save_report(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving || self.busy {
            return;
        }
        let Some(message) = self
            .messages
            .iter()
            .rev()
            .find(|message| message.role == "assistant" && !message.text.trim().is_empty())
        else {
            return;
        };
        let markdown = message.text.clone();
        if markdown.len() > 4 * 1024 * 1024 {
            self.set_status(
                tr(cx, "The report exceeds CalmMD's 4 MiB note limit.").to_owned(),
                cx,
            );
            cx.notify();
            return;
        }
        let epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_secs())
            .unwrap_or_default();
        let name = format!("Research report {epoch}.md");
        let services = self.services.clone();
        let panel = cx.entity();
        let handle = window.window_handle();
        let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel();
        self.saving = true;
        self.set_status(tr(cx, "Saving report to OKFGraph…").to_owned(), cx);
        self.model_progress = Some(ModelFetchProgress {
            file: String::new(),
            file_index: 0,
            file_count: 0,
            bytes_completed: 0,
            total_bytes: 0,
        });
        let progress_panel = panel.clone();
        cx.spawn(async move |_, cx| {
            while let Some(progress) = progress_rx.recv().await {
                let _ = progress_panel.update(cx, |panel, cx| {
                    panel.model_progress = Some(progress);
                    cx.notify();
                });
            }
        })
        .detach();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let library = services.library()?;
                    let library_id = library.id().to_owned();
                    library.prepare_embedding_model(move |progress| {
                        let _ = progress_tx.send(progress);
                    })?;
                    let created = library.create_note(&name)?;
                    library.save(&created.id, created.revision, &markdown)?;
                    library.note(&created.id).map(|note| (library_id, note))
                })
                .await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = panel.update(cx, |panel, cx| {
                    panel.saving = false;
                    panel.model_progress = None;
                    match result {
                        Ok((library_id, note)) => {
                            panel.set_status(
                                tr(cx, "Report saved to the OKFGraph Inbox").to_owned(),
                                cx,
                            );
                            panel.state.update(cx, |state, cx| {
                                state.open_library_note(library_id, note.clone(), true, cx);
                            });
                        }
                        Err(error) => panel.set_status(crate::locale::message(cx, &error), cx),
                    }
                    cx.notify();
                });
                window.refresh();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for ResearchPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::global(cx);
        let mut messages = div()
            .id("research-messages")
            .v_flex()
            .flex_1()
            .min_h(px(0.))
            .gap_2()
            .p_3()
            .overflow_y_scroll();
        for (index, message) in self.messages.iter().enumerate() {
            let is_user = message.role == "user";
            let mut bubble = div()
                .id(ElementId::Name(format!("research-message-{index}").into()))
                .v_flex()
                .gap_1()
                .rounded_md()
                .p_3()
                .bg(if is_user {
                    theme.selection
                } else {
                    theme.muted
                })
                .child(
                    Label::new(if is_user {
                        tr(cx, "You")
                    } else {
                        tr(cx, "Research")
                    })
                    .text_color(theme.muted_foreground),
                );
            if is_user {
                if let Some((name, _)) = &message.attachment {
                    bubble = bubble
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .child(Icon::new(IconName::Paperclip).size(px(13.)))
                                .child(Label::new(name.clone()).text_sm()),
                        )
                        .child(Label::new(tr(
                            cx,
                            "Long message attached for this request.",
                        )));
                } else {
                    bubble = bubble.child(Label::new(message.text.clone()));
                }
            } else if !message.text.is_empty() {
                let content =
                    preview::view(&message.text, self.state.clone(), self.platform.clone(), cx);
                bubble = bubble.child(content);
            } else if self.busy {
                bubble = bubble.child(Label::new(tr(cx, "Thinking…")));
            }
            messages = messages.child(bubble);
        }

        let activity_bubble = (self.busy && !self.activity.is_empty()).then(|| {
            let mut lines = div().v_flex().gap(px(2.));
            for (index, text) in self.activity.iter().enumerate() {
                let is_latest = index + 1 == self.activity.len();
                lines = lines.child(
                    div()
                        .h_flex()
                        .h(px(18.))
                        .min_w(px(0.))
                        .items_center()
                        .gap(px(8.))
                        .child(div().size(px(5.)).rounded_full().bg(if is_latest {
                            theme.accent
                        } else {
                            theme.muted_foreground
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(
                                    Label::new(text.clone())
                                        .text_sm()
                                        .text_color(theme.muted_foreground),
                                ),
                        ),
                );
            }
            div()
                .id("research-tool-activity")
                .mx(px(12.))
                .mb(px(4.))
                .max_h(px(78.))
                .overflow_hidden()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.muted)
                .px(px(10.))
                .py(px(6.))
                .child(lines)
        });
        let status_bubble = self
            .loading_model
            .as_ref()
            .map(|(name, start)| {
                format!(
                    "{} {} · {} s",
                    tr(cx, "Loading model"),
                    name,
                    start.elapsed().as_secs()
                )
            })
            .or_else(|| self.status.clone())
            .map(|status| {
                div()
                    .id("research-status-bubble")
                    .mx(px(12.))
                    .mb(px(6.))
                    .self_end()
                    .max_w(px(360.))
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .px(px(10.))
                    .py(px(7.))
                    .child(
                        Label::new(status)
                            .text_sm()
                            .text_color(theme.muted_foreground),
                    )
            });

        let can_save = !self.busy
            && !self.saving
            && self
                .messages
                .iter()
                .any(|message| message.role == "assistant" && !message.text.trim().is_empty());
        let header = div()
            .h_flex()
            .items_center()
            .gap_2()
            .px(px(10.))
            .py(px(8.))
            .border_b_1()
            .border_color(theme.border)
            .child(Label::new(tr(cx, "Research")))
            .child(div().flex_1())
            .child(
                Select::new(&self.provider_select)
                    .placeholder(tr(cx, "Choose provider"))
                    .disabled(self.busy)
                    .w(px(180.)),
            );

        let mut attachment_chips = div().h_flex().flex_wrap().gap_1();
        for (index, attachment) in self.attachments.iter().enumerate() {
            let panel = cx.entity();
            attachment_chips = attachment_chips.child(
                Button::new(ElementId::Name(
                    format!("research-attachment-{index}").into(),
                ))
                .label(format!("{} ×", attachment.name))
                .ghost()
                .compact()
                .tooltip(tr(cx, "Remove attachment"))
                .on_click(move |_, _, cx| {
                    let _ = panel.update(cx, |panel, cx| panel.remove_attachment(index, cx));
                }),
            );
        }
        let active_model = self.settings.provider(self.provider).selected_model.clone();
        let panel = cx.entity();
        let model_row = div()
            .h_flex()
            .items_center()
            .gap_1()
            .child(
                div().flex_1().min_w(px(0.)).overflow_hidden().child(
                    Button::new("research-model-settings")
                        .ghost()
                        .compact()
                        .w_full()
                        .min_w(px(0.))
                        .disabled(self.busy)
                        .tooltip(format!("{} · {}", active_model, tr(cx, "Model settings")))
                        .child(
                            div()
                                .w_full()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(active_model.clone()),
                        )
                        .on_click(move |_, window, cx| model_settings(panel.clone(), window, cx)),
                ),
            )
            .child(model_picker(
                self.model_catalog.clone(),
                active_model,
                self.busy,
                cx.entity(),
                cx,
            ))
            .child(
                Button::new("research-allow-notes")
                    .icon(if self.allow_new_notes {
                        IconName::FilePlus
                    } else {
                        IconName::FileText
                    })
                    .toggled(self.allow_new_notes)
                    .ghost()
                    .compact()
                    .disabled(self.busy)
                    .tooltip(tr(
                        cx,
                        if self.allow_new_notes {
                            "Allow new notes: On"
                        } else {
                            "Allow new notes: Off"
                        },
                    ))
                    .accessibility_label(tr(
                        cx,
                        if self.allow_new_notes {
                            "Allow new notes: On"
                        } else {
                            "Allow new notes: Off"
                        },
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.allow_new_notes = !this.allow_new_notes;
                        cx.notify();
                    })),
            );

        let composer_shell = div()
            .id("research-composer-shell")
            .w_full()
            .h(px(126.))
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .shadow(vec![BoxShadow {
                color: Hsla {
                    a: 0.12,
                    ..theme.foreground
                },
                offset: point(px(0.), px(2.)),
                blur_radius: px(9.),
                spread_radius: px(0.),
                inset: true,
            }])
            .child(
                Textarea::new(&self.composer)
                    .appearance(false)
                    .bordered(false)
                    .text_size(px(14.))
                    .p_2()
                    .h_full()
                    .on_paste({
                        let panel = cx.entity().downgrade();
                        move |item, _, cx| {
                            for entry in &item.entries {
                                match entry {
                                    ClipboardEntry::Image(image) => {
                                        let result = image_to_lossless_png(image);
                                        if let Some(panel) = panel.upgrade() {
                                            let _ = panel.update(cx, |panel, cx| match result {
                                                Ok(bytes) => {
                                                    let number = panel
                                                        .attachments
                                                        .iter()
                                                        .filter(|item| {
                                                            matches!(
                                                                item.content,
                                                                AttachmentContent::Png(_)
                                                            )
                                                        })
                                                        .count()
                                                        + 1;
                                                    panel.add_image_attachment(
                                                        format!("Pasted image {number}.png"),
                                                        bytes,
                                                        cx,
                                                    );
                                                }
                                                Err(error) => panel.set_status(error, cx),
                                            });
                                        }
                                        return true;
                                    }
                                    ClipboardEntry::ExternalPaths(paths) => {
                                        if let Some(panel) = panel.upgrade() {
                                            let paths = paths.paths().to_vec();
                                            let _ = panel.update(cx, |panel, cx| {
                                                panel.attach_files(paths, cx)
                                            });
                                        }
                                        return true;
                                    }
                                    ClipboardEntry::String(_) => {}
                                }
                            }
                            false
                        }
                    }),
            );
        let composer_shell = if self.busy {
            composer_shell
                .with_animation(
                    "research-composer-rainbow-glow",
                    Animation::new(std::time::Duration::from_secs(5))
                        .repeat()
                        .with_max_fps(18.),
                    |shell, phase| {
                        let glow = Hsla {
                            h: phase.fract(),
                            s: 0.72,
                            l: 0.58,
                            a: 0.38,
                        };
                        shell.border_color(glow).shadow(vec![
                            BoxShadow {
                                color: Hsla {
                                    a: 0.10,
                                    ..rgb(0x000000).into()
                                },
                                offset: point(px(0.), px(2.)),
                                blur_radius: px(9.),
                                spread_radius: px(0.),
                                inset: true,
                            },
                            BoxShadow {
                                color: glow,
                                offset: point(px(0.), px(0.)),
                                blur_radius: px(12.),
                                spread_radius: px(1.),
                                inset: false,
                            },
                        ])
                    },
                )
                .into_any_element()
        } else {
            composer_shell.into_any_element()
        };
        let panel_for_drop = cx.entity();
        let footer = div()
            .v_flex()
            .gap_2()
            .p_3()
            .border_t_1()
            .border_color(theme.border)
            .child(model_row)
            .when(!self.attachments.is_empty(), |footer| {
                footer.child(attachment_chips)
            })
            .child(composer_shell)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1())
                    .child(
                        Button::new("research-save-report")
                            .icon(IconName::Save)
                            .ghost()
                            .compact()
                            .disabled(!can_save)
                            .tooltip(tr(cx, "Save to Library"))
                            .accessibility_label(tr(cx, "Save to Library"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_report(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("research-attach-active")
                            .icon(IconName::Paperclip)
                            .disabled(self.state.read(cx).active_ref().is_none())
                            .ghost()
                            .compact()
                            .tooltip(tr(
                                cx,
                                "Attach the current CalmMD document to this conversation",
                            ))
                            .accessibility_label(tr(cx, "Attach Active Document"))
                            .on_click(
                                cx.listener(|this, _, _, cx| this.attach_active_document(cx)),
                            ),
                    )
                    .child(
                        Button::new("research-attach-file")
                            .icon(IconName::FilePlus)
                            .ghost()
                            .compact()
                            .tooltip(tr(
                                cx,
                                "Attach a Markdown or text file without importing it",
                            ))
                            .accessibility_label(tr(cx, "Attach File…"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(paths) = rfd::FileDialog::new()
                                    .add_filter("Markdown and text", &["md", "markdown", "txt"])
                                    .pick_files()
                                {
                                    this.attach_files(paths, cx);
                                }
                            })),
                    )
                    .child(if self.busy {
                        Button::new("research-stop")
                            .icon(IconName::Square)
                            .ghost()
                            .compact()
                            .tooltip(tr(cx, "Stop"))
                            .accessibility_label(tr(cx, "Stop"))
                            .on_click(cx.listener(|this, _, _, cx| this.stop_run(cx)))
                    } else {
                        Button::new("research-send")
                            .icon(IconName::Send)
                            .custom(
                                ButtonCustomVariant::new(cx)
                                    .color(theme.accent)
                                    .foreground(if theme.accent.l < 0.54 {
                                        rgb(0xffffff).into()
                                    } else {
                                        rgb(0x151515).into()
                                    })
                                    .hover(theme.accent.opacity(0.86))
                                    .active(theme.accent),
                            )
                            .bg(theme.accent)
                            .compact()
                            .disabled(self.saving)
                            .tooltip(tr(cx, "Send"))
                            .accessibility_label(tr(cx, "Send"))
                            .on_click(cx.listener(|this, _, window, cx| this.start_run(window, cx)))
                    }),
            );

        let _ = window;
        div()
            .id("research-panel")
            .v_flex()
            .size_full()
            .min_w(px(280.))
            .bg(theme.background)
            .border_l_1()
            .border_color(theme.border)
            .child(header)
            .when_some(self.model_progress.clone(), |root, progress| {
                root.child(
                    div()
                        .px_3()
                        .pt_2()
                        .child(super::library::model_progress_view(&progress, cx)),
                )
            })
            .child(messages)
            .when_some(activity_bubble, |root, bubble| root.child(bubble))
            .when_some(status_bubble, |root, bubble| root.child(bubble))
            .child(footer)
            .can_drop(|value, _, _| value.downcast_ref::<ExternalPaths>().is_some())
            .on_drop::<ExternalPaths>(move |paths, _, cx| {
                let dropped = paths.paths().to_vec();
                let _ = panel_for_drop.update(cx, |panel, cx| panel.attach_files(dropped, cx));
            })
    }
}
