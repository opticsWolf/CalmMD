use super::*;
use crate::{
    menu_dialogs::text_prompt,
    research_agent::{
        self, AgentEvent, CompactionLevel, CompactionSummary, OllamaTuning, Provider, ProviderOptions,
    },
    research_chat::{
        scope_key, AttemptRecord, AttemptState, ChatMessage, ChatSnapshot, ChatStorage, ChatSummary,
        StoredAttachment, ToolCallView, ToolResultView,
    },
};
use calmmd_core::core::library::ModelFetchProgress;
use rig_core::{
    completion::Message as RigMessage,
    conversation::{MessageId, FILE_OPEN},
    message::{ImageDetail, ImageMediaType, UserContent},
};
use gpui_kit::{
    assets::IconName,
    component::{
        input::{InputEvent, InputState, Textarea, TextareaState},
        scroll::{Scrollbar, ScrollbarMode},
        Icon,
    },
    Animation, AnimationExt, BoxShadow, Hsla,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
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
const PROVIDER_SETTINGS_OPTION: &str = "Provider settings";
const ADD_PROVIDER_OPTION: &str = "+ Add online provider";
const RESEARCH_SETTINGS_KEY: &str = "gpui/research-settings";
pub(super) mod history;

fn model_catalog_contains(catalog: &[String], model: &str) -> bool {
    catalog.iter().any(|name| name == model)
}

fn display_chat_title(cx: &App, title: &str) -> String {
    if title.trim().is_empty() {
        tr(cx, "New chat").to_owned()
    } else {
        title.to_owned()
    }
}

/// Rig recognises this framing so a reopened chat can separate evidence text
/// from the user's own request without trusting anything inside the file.
fn file_attachment(name: &str, text: &str) -> UserContent {
    let safe = name.replace(['\r', '\n'], " ").replace('"', "'");
    UserContent::text(format!(
        "{}path=\"{}\">\n{}\n</file>",
        FILE_OPEN, safe, text
    ))
}

fn transient_bubble<T: Clone + PartialEq + 'static>(
    id: &'static str,
    content: Option<T>,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
    render: impl FnOnce(T) -> AnyElement,
) -> Option<AnyElement> {
    let presence = gpui_kit::base::Presence::new((id, "fade"), content.is_some())
        .transition(gpui_kit::base::Transition::new(
            std::time::Duration::from_millis(190),
        ))
        .sample(window, cx);
    let cached = window.use_keyed_state((id, 0_u32), cx, |_, _| None::<T>);
    if content.is_some() && cached.read(cx) != &content {
        cached.update(cx, |cached, _| *cached = content);
    }
    if !presence.should_render() {
        return None;
    }
    let value = cached.read(cx).clone()?;
    Some(
        div()
            .id(id)
            .flex_shrink_0()
            .rounded_md()
            .bg(theme.info.opacity(0.16))
            .px_2()
            .py_1()
            .opacity(presence.progress)
            .child(render(value))
            .into_any_element(),
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct ProviderSettings {
    id: String,
    name: String,
    base_url: String,
    models_endpoint: String,
    requires_session_id: bool,
    preset: String,
    routing: String,
    fallbacks: bool,
    auth: String,
    auth_header: String,
    limits: HashMap<String, (u32, u32)>,
    output_defaults: HashMap<String, u32>,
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
            preset: String::new(),
            routing: "Default".into(),
            fallbacks: true,
            auth: "Bearer Token".into(),
            auth_header: String::new(),
            limits: HashMap::new(),
            output_defaults: HashMap::new(),
            model_profiles: HashMap::new(),
        }
    }
}

impl ProviderSettings {
    fn is_online_placeholder(&self) -> bool {
        (self.name == "Online provider"
            || (self.id == "online" && self.name == "OpenAI Compatible"))
            && self.base_url.trim_end_matches('/') == "https://api.openai.com/v1"
            && self.models_endpoint.is_empty()
            && self.preset.is_empty()
            && self.api_key.is_empty()
    }

    fn same_connection(&self, other: &Self) -> bool {
        self.base_url == other.base_url
            && self.models_endpoint == other.models_endpoint
            && self.preset == other.preset
            && self.auth == other.auth
            && self.auth_header == other.auth_header
            && self.api_key == other.api_key
    }

    fn http(&self) -> Result<rig_reqwest::reqwest::Client, String> {
        rig_reqwest::reqwest::Client::builder()
            .default_headers(self.headers()?)
            .redirect(rig_reqwest::reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| e.to_string())
    }
    fn native(&self) -> bool {
        self.id == "ollama" && (self.preset.is_empty() || self.preset == "Ollama")
    }
    fn headers(&self) -> Result<rig_reqwest::reqwest::header::HeaderMap, String> {
        use rig_reqwest::reqwest::header::{HeaderMap, HeaderName, HeaderValue};
        let mut headers = HeaderMap::new();
        if !self.api_key.is_empty() {
            let (name, value) = match (self.id.as_str(), self.auth.as_str()) {
                ("ollama", "None") => return Ok(headers),
                ("ollama", "Basic Auth") => {
                    use base64::Engine;
                    (
                        "authorization",
                        format!(
                            "Basic {}",
                            base64::engine::general_purpose::STANDARD.encode(&self.api_key)
                        ),
                    )
                }
                ("ollama", "Custom Header") => (self.auth_header.as_str(), self.api_key.clone()),
                _ => ("authorization", format!("Bearer {}", self.api_key)),
            };
            let mut value =
                HeaderValue::from_str(&value).map_err(|_| "Invalid credential characters")?;
            value.set_sensitive(true);
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).map_err(|_| "Invalid header name")?,
                value,
            );
        }
        Ok(headers)
    }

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
            preset: String::new(),
            routing: "Default".into(),
            fallbacks: true,
            auth: "Bearer Token".into(),
            auth_header: String::new(),
            limits: HashMap::new(),
            output_defaults: HashMap::new(),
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
            preset: String::new(),
            routing: "Default".into(),
            fallbacks: true,
            auth: "Bearer Token".into(),
            auth_header: String::new(),
            limits: HashMap::new(),
            output_defaults: HashMap::new(),
            model_profiles: HashMap::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct ModelProfile {
    context: Option<u32>,
    threshold: Option<u32>,
    reasoning: String,
    instructions: String,
    stops: Vec<String>,
    unlimited: bool,
    temperature: f64,
    top_p: f64,
    max_tokens: u64,
    #[serde(default)]
    use_provider_output: bool,
    compaction: Option<CompactionLevel>,
    local: OllamaTuning,
    #[serde(default = "legacy_sampling")]
    send_sampling: bool,
}

fn legacy_sampling() -> bool {
    true
}

impl Default for ModelProfile {
    fn default() -> Self {
        Self {
            context: None,
            threshold: None,
            reasoning: "Provider Default".into(),
            instructions: String::new(),
            stops: Vec::new(),
            unlimited: false,
            temperature: 0.2,
            top_p: 0.9,
            max_tokens: 4096,
            use_provider_output: true,
            compaction: None,
            local: Default::default(),
            send_sampling: false,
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

mod forms;
mod model_config;
use model_config::{model_picker, model_settings, thinking_picker};

fn provider_label(provider: Provider) -> &'static str {
    provider.label()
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
    for provider in &mut settings.online_providers {
        if provider.id == "online"
            && provider.name == "Online provider"
            && !provider.is_online_placeholder()
        {
            provider.name =
                if provider.base_url.trim_end_matches('/') == "https://api.openai.com/v1" {
                    "OpenAI".to_owned()
                } else {
                    "OpenAI Compatible".to_owned()
                };
        }
    }
    if settings.active_online_provider().is_online_placeholder() {
        if let Some(provider) = settings
            .online_providers
            .iter()
            .find(|provider| !provider.is_online_placeholder())
        {
            settings.selected_online_provider_id = provider.id.clone();
        } else {
            settings.provider = Provider::Ollama;
        }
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

#[derive(Default)]
struct Catalog {
    names: Vec<String>,
    limits: HashMap<String, (u32, u32)>,
    output_defaults: HashMap<String, u32>,
}

async fn discover_models(profile: &ProviderSettings) -> Result<Catalog, String> {
    let url = if profile.native() {
        format!("{}/api/tags", profile.base_url.trim_end_matches('/'))
    } else {
        if profile.models_endpoint.is_empty() {
            return Err("Automatic model fetching is disabled.".into());
        }
        profile.models_endpoint.clone()
    };
    let mut request = profile.http()?.get(url);
    if profile.preset == "Anthropic" {
        request = request
            .header("anthropic-version", "2023-06-01")
            .header("x-api-key", &profile.api_key);
    }
    let response = request.send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("Model list returned HTTP {}", response.status()));
    }
    let value: Value = response.json().await.map_err(|e| e.to_string())?;
    let rows = value["data"]
        .as_array()
        .or_else(|| value["models"].as_array())
        .ok_or("Model list response has no model array")?;
    let mut out = Catalog::default();
    for row in rows {
        let Some(id) = row["id"].as_str().or_else(|| row["name"].as_str()) else {
            continue;
        };
        let context = row["context_length"]
            .as_u64()
            .or_else(|| row["max_input_tokens"].as_u64())
            .unwrap_or(0)
            .min(2_000_000) as u32;
        let output = row["top_provider"]["max_completion_tokens"]
            .as_u64()
            .or_else(|| row["max_output_tokens"].as_u64())
            .or_else(|| row["max_completion_tokens"].as_u64())
            .unwrap_or(0)
            .min(1_000_000) as u32;
        out.names.push(id.into());
        out.limits.insert(id.into(), (context, output));
        if let Some(default) = row["default_max_output_tokens"]
            .as_u64()
            .or_else(|| row["default_max_completion_tokens"].as_u64())
            .or_else(|| row["top_provider"]["default_max_completion_tokens"].as_u64())
            .and_then(|tokens| u32::try_from(tokens).ok())
            .filter(|&tokens| tokens > 0)
        {
            out.output_defaults.insert(id.into(), default);
        }
    }
    dedupe_models(&mut out.names);
    Ok(out)
}

async fn probe(
    mut draft: ProviderSettings,
) -> Result<(Catalog, Vec<(String, u64)>, String), String> {
    if !draft.native() && draft.models_endpoint.is_empty() {
        draft.models_endpoint = format!("{}/models", draft.base_url.trim_end_matches('/'));
    }
    let models = discover_models(&draft).await?;
    let mut loaded = vec![];
    let mut version = String::new();
    if draft.native() {
        let client = draft.http()?;
        let base = draft.base_url.trim_end_matches('/');
        for suffix in ["version", "ps"] {
            let info: Value = client
                .get(format!("{base}/api/{suffix}"))
                .send()
                .await
                .map_err(|e| e.to_string())?
                .error_for_status()
                .map_err(|e| e.to_string())?
                .json()
                .await
                .map_err(|e| e.to_string())?;
            if suffix == "version" {
                version = info["version"].as_str().unwrap_or("").into();
            } else if let Some(rows) = info["models"].as_array() {
                loaded.extend(rows.iter().filter_map(|m| {
                    m["name"]
                        .as_str()
                        .map(|name| (name.to_owned(), m["size_vram"].as_u64().unwrap_or(0)))
                }));
            }
        }
    }
    Ok::<_, String>((models, loaded, version))
}

fn dedupe_models(models: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    models.retain(|model| !model.trim().is_empty() && seen.insert(model.clone()));
    models.sort_by_key(|model| model.to_lowercase());
}

fn provider_items(settings: &ResearchSettings, cx: &App) -> Vec<String> {
    let mut items = vec![selected_provider_label(settings, Provider::Ollama, cx)];
    items.extend(
        settings
            .online_providers
            .iter()
            .filter(|provider| !provider.is_online_placeholder())
            .map(|provider| provider.name.clone()),
    );
    items.push(tr(cx, ADD_PROVIDER_OPTION).to_owned());
    items.push(tr(cx, PROVIDER_SETTINGS_OPTION).to_owned());
    items
}

fn selected_provider_label(settings: &ResearchSettings, provider: Provider, cx: &App) -> String {
    match provider {
        Provider::Ollama => {
            if settings.ollama.native() {
                tr(cx, provider_label(Provider::Ollama)).to_owned()
            } else {
                format!("{} (local)", settings.ollama.preset)
            }
        }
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
    let discovered = Rc::new(RefCell::new(None::<(String, String, Catalog)>));
    let refresh_status = Rc::new(RefCell::new(String::new()));
    let refreshing = Rc::new(Cell::new(false));
    let local = provider_id == "ollama";
    let initial = if profile.preset.is_empty() {
        if local {
            "Ollama"
        } else if profile.id == "opencode-go" {
            "OpenCode Go"
        } else {
            "Custom (OpenAI-Compatible)"
        }
    } else {
        &profile.preset
    };
    let preset = Rc::new(RefCell::new(initial.to_string()));
    let routing = Rc::new(RefCell::new(profile.routing.clone()));
    let fallbacks = Rc::new(Cell::new(profile.fallbacks));
    let auth = Rc::new(RefCell::new(profile.auth.clone()));
    let header =
        cx.new(|cx| InputState::new(window, cx).default_value(profile.auth_header.clone()));
    let reveal = Rc::new(Cell::new(false));
    let pull_tag = cx.new(|cx| InputState::new(window, cx).placeholder("qwen3:8b"));
    let resident = Rc::new(RefCell::new(Vec::<(String, u64)>::new()));
    let pull_percent = Rc::new(Cell::new(0u32));
    if local {
        let draft = profile.clone();
        let (feedback, resident, busy, store, handle) = (
            refresh_status.clone(),
            resident.clone(),
            refreshing.clone(),
            discovered.clone(),
            window.window_handle(),
        );
        busy.set(true);
        *feedback.borrow_mut() = "Checking connection…".into();
        let base = draft.base_url.clone();
        let list = draft.models_endpoint.clone();
        let job = panel.read(cx).services.runtime_handle().spawn(probe(draft));
        cx.spawn(async move |cx| {
            let result = job.await.map_err(|e| e.to_string()).and_then(|v| v);
            let _ = handle.update(cx, |_, w, _| {
                busy.set(false);
                match result {
                    Ok((catalog, models, version)) => {
                        *feedback.borrow_mut() =
                            format!("✓ Connected {version} · {} installed", catalog.names.len());
                        *resident.borrow_mut() = models;
                        *store.borrow_mut() = Some((base, list, catalog));
                    }
                    Err(e) => *feedback.borrow_mut() = format!("Offline · {e}"),
                };
                w.refresh();
            });
        })
        .detach();
    }
    let test_outcome = Rc::new(RefCell::new(None::<(ProviderSettings, bool)>));
    let test_input_subscriptions: Vec<_> = [&endpoint, &models_endpoint, &api_key, &header]
        .into_iter()
        .map(|input| {
            window.subscribe(input, cx, |_, event, window, _| {
                if matches!(event, InputEvent::Change) {
                    window.refresh();
                }
            })
        })
        .collect();
    let placement = DialogPlacement::near(window);
    window.open_dialog(cx, move |dialog, window, cx| {
        let _test_input_subscriptions = &test_input_subscriptions;
        let dialog = placement.apply(dialog, px(590.), px(540.), window, cx);
        let clear_key_button = clear_key.clone();
        let clear_key_label = clear_key.clone();
        let session_toggle = require_session_id.clone();
        let session_label = require_session_id.clone();
        let key_persistence = if cfg!(windows) {
            tr(cx, "API keys are protected with Windows DPAPI on this device.")
        } else {
            tr(cx, "API keys stay in memory for this session on this platform.")
        };
        let active=preset.borrow().clone();
        let apply_preset={
            let (preset,name,url,list,session,key,clear,routing,fallbacks)=(preset.clone(),provider_name.clone(),endpoint.clone(),models_endpoint.clone(),require_session_id.clone(),api_key.clone(),clear_key.clone(),routing.clone(),fallbacks.clone());
            move |id:&str,w:&mut Window,c:&mut App|{
                let (base,models,_)=forms::urls(id);
                if *preset.borrow()!=id {clear.set(true);key.update(c,|i,c|i.set_value("",w,c));}
                *preset.borrow_mut()=id.into();session.set(id=="OpenCode Go");*routing.borrow_mut()="Default".into();fallbacks.set(true);
                if !local{name.update(c,|i,c|i.set_value(id.to_owned(),w,c));}
                url.update(c,|i,c|i.set_value(base,w,c));list.update(c,|i,c|i.set_value(models,w,c));w.refresh();
            }
        };
        let apply=apply_preset.clone();
        let menu=forms::choice("provider-preset",active.clone(),if local{forms::LOCAL}else{forms::ONLINE},move |id,w,c|apply(id,w,c));
        let new_panel=panel.clone();
        let (url,list_url,key,clear)=(endpoint.clone(),models_endpoint.clone(),api_key.clone(),clear_key.clone());
        let (catalog,feedback,busy)=(discovered.clone(),refresh_status.clone(),refreshing.clone());
        let mut original=profile.clone();original.preset=active.clone();original.auth=auth.borrow().clone();original.auth_header=header.read(cx).value().to_string();
        let resident_result=resident.clone();
        let runtime=panel.read(cx).services.runtime_handle().clone();
        let connection = move |cx: &App| {
            let mut draft = original.clone();
            draft.base_url = url.read(cx).value().trim().to_owned();
            draft.models_endpoint = list_url.read(cx).value().trim().to_owned();
            let entered = key.read(cx).value();
            if clear.get() || !entered.trim().is_empty() {
                draft.api_key = entered.trim().into();
            } else if draft.base_url != original.base_url
                || draft.models_endpoint != original.models_endpoint
            {
                draft.api_key.clear();
            }
            draft
        };
        let button_color = if refreshing.get() {
            None
        } else {
            let current = connection(cx);
            test_outcome.borrow().as_ref()
                .filter(|(tested, _)| tested.same_connection(&current))
                .map(|(_, success)| {
                    let theme = Theme::global(cx);
                    if *success { theme.success } else { theme.danger }
                })
        };
        let result_slot = test_outcome.clone();
        let test_button = Button::new("provider-refresh")
            .icon(IconName::RefreshCw)
            .label(if refreshing.get() { "Testing…" } else if local { "Test & Refresh" } else { "Test connection" })
            .loading(refreshing.get())
            .disabled(refreshing.get())
            .when_some(button_color, |button, color| {
                button.custom(ButtonCustomVariant::new(cx)
                    .hover(color.opacity(0.88))
                    .active(color.opacity(0.8))
                    .foreground(on_accent(color)))
                    .bg(color)
                    .text_color(on_accent(color))
            })
            .on_click(move |_, window, cx| {
                let draft = connection(cx);
                let tested = draft.clone();
                busy.set(true);
                result_slot.borrow_mut().take();
                *feedback.borrow_mut() = tr(cx, "Finding available models…").into();
                window.refresh();
                let job = runtime.spawn(probe(draft));
                let (catalog, feedback, busy, result_slot, resident_result) =
                    (catalog.clone(), feedback.clone(), busy.clone(), result_slot.clone(), resident_result.clone());
                let handle = window.window_handle();
                cx.spawn(async move |cx| {
                    let result = job.await.map_err(|error| error.to_string()).and_then(|result| result);
                    let _ = handle.update(cx, |_, window, _| {
                        busy.set(false);
                        let endpoint = tested.base_url.clone();
                        let list = tested.models_endpoint.clone();
                        *result_slot.borrow_mut() = Some((tested, result.is_ok()));
                        match result {
                            Ok((models, loaded, version)) => {
                                *resident_result.borrow_mut() = loaded;
                                *feedback.borrow_mut() = format!("✓ Connected {version} · {} models", models.names.len());
                                *catalog.borrow_mut() = Some((endpoint, list, models));
                            }
                            Err(error) => *feedback.borrow_mut() = error,
                        }
                        window.refresh();
                    });
                }).detach();
            });
        let mut test_button=Some(test_button);
        let mut body=div().v_flex().gap_2().child(forms::hint(if local {"Configure local daemon endpoint, authentication, and model registry"}else{"Configure API authentication, endpoints, and routing"},cx))
            .child(Label::new(if local{"Local backend preset"}else{"Provider preset"}))
            .child(div().h_flex().gap_2().child(menu).when(!local,|row|row.child(Button::new("new-provider").label("+ New").on_click(move |_,w,c|{w.close_dialog(c);open_provider_settings(new_panel.clone(),None,w,c);}))));
        if !local {body=body.child(Label::new("Display name")).child(forms::field(&provider_name));}
        let native=local && active=="Ollama";
        if local {let toggle=show_auth.clone();body=body.child(Button::new("auth-section").label("Endpoint authentication").icon(if toggle.get(){IconName::ChevronDown}else{IconName::ChevronRight}).ghost().on_click(move|_,w,_|{toggle.set(!toggle.get());w.refresh();}));}
        if !local || show_auth.get(){
            if local {body=body.child(forms::setting("auth-type",&auth,&["None","Bearer Token","Basic Auth","Custom Header"]));
                if *auth.borrow()=="Custom Header"{body=body.child(Label::new("Header name")).child(forms::field(&header));}}
            if !local || *auth.borrow()!="None" {
                let (reveal,key)=(reveal.clone(),api_key.clone());
                let suffix=Button::new("show-key").ghost().compact().label(if reveal.get(){"Hide"}else{"Show"}).on_click(move|_,w,c|{reveal.set(!reveal.get());key.update(c,|i,c|i.set_masked(!reveal.get(),w,c));w.refresh();});
                body=body.child(div().h_flex().justify_between().child(Label::new(if local && *auth.borrow()=="Basic Auth"{"Credential (username:password)"}else{"API key"}))
                    .child(Button::new("clear-key").ghost().compact().label(if clear_key_label.get(){"Keep saved key"}else{"Clear saved key"}).on_click(move |_,w,_|{clear_key_button.set(!clear_key_button.get());w.refresh();})))
                    .child(div().h_flex().items_center().gap_2().child(div().flex_1().child(forms::field(&api_key).suffix(suffix))).when(!local,|row|row.children(test_button.take()))).child(forms::hint(key_persistence,cx));
                let console=forms::urls(&active).2;
                if !console.is_empty(){body=body.child(Button::new("provider-keys").label("Open provider key console ↗").ghost().compact().on_click(move|_,_,c|c.open_url(console)));}
            }
        }
        body=body.child(Label::new("Endpoint URL")).child(div().h_flex().gap_2().items_center().child(div().flex_1().child(forms::field(&endpoint).font_family("Consolas"))).children(test_button.take()));
        if !native {body=body.child(Label::new("Model list URL (optional)")).child(forms::field(&models_endpoint).font_family("Consolas")).child(forms::hint("Leave blank to enter model IDs manually.",cx));}
        if native {body=body.child(forms::hint("For LAN access, configure OLLAMA_HOST on the daemon host.",cx));}
        let card=div().v_flex().gap_1().p_2().rounded_md().bg(Theme::global(cx).muted);
        if active=="OpenCode Go"{body=body.child(card.child(gpui_kit::component::switch::Switch::new("session-header").label("OpenCode session header").checked(session_label.get()).on_change(move|value,w,_|{session_toggle.set(*value);w.refresh();})).child(forms::hint("Attach session tracking metadata for sticky routing",cx)));}
        else if active=="OpenRouter"{let flag=fallbacks.clone();body=body.child(card.child(Label::new("Routing preference")).child(forms::setting("routing",&routing,&["Default","Lowest Price","Highest Throughput","Zero Data Retention Only"])).child(gpui_kit::component::switch::Switch::new("fallbacks").label("Allow fallbacks").checked(flag.get()).on_change(move|value,w,_|{flag.set(*value);w.refresh();})));}
        let status=refresh_status.borrow().clone();
        let status_color=if refreshing.get(){Theme::global(cx).muted_foreground}else if status.starts_with('✓'){Theme::global(cx).success}else{Theme::global(cx).danger};
        if !status.is_empty(){body=body.child(Label::new(status.clone()).text_color(status_color));}
        if pull_percent.get()>0 && refreshing.get(){body=body.child(div().h(px(4.)).w_full().rounded_full().bg(Theme::global(cx).muted).child(div().h_full().w(relative(pull_percent.get() as f32/100.)).bg(Theme::global(cx).accent)));}
        if native{
            body=body.child(Label::new("Installed models")).child(forms::field(&pull_tag));
            let mgmt=|id:String,label:String,unload:Option<String>|{
                let (endpoint,key,tag,feedback,busy,auth,header,clear,profile,resident)=(endpoint.clone(),api_key.clone(),pull_tag.clone(),refresh_status.clone(),refreshing.clone(),auth.clone(),header.clone(),clear_key.clone(),profile.clone(),resident.clone());
                let runtime=panel.read(cx).services.runtime_handle().clone();let progress=pull_percent.clone();
                Button::new(SharedString::from(id)).label(label).compact().disabled(busy.get()).on_click(move|_,w,c|{
                    let name=unload.clone().unwrap_or_else(||tag.read(c).value().trim().into());if name.is_empty(){*feedback.borrow_mut()="Enter a model tag.".into();w.refresh();return;}
                    let mut draft=profile.clone();draft.base_url=endpoint.read(c).value().trim().into();draft.auth=auth.borrow().clone();draft.auth_header=header.read(c).value().to_string();
                    let entered=key.read(c).value();if clear.get() || !entered.is_empty() || draft.base_url!=profile.base_url{draft.api_key=entered.to_string();}
                    let removing=unload.is_some();let copied=name.clone();let (tx,mut rx)=tokio::sync::watch::channel((String::new(),0u32));let job=runtime.spawn(async move{
                        let client=draft.http()?;
                        if !removing{return forms::pull(&client,&draft.base_url,&copied,tx).await;}
                        let result:Value=client.post(format!("{}/api/generate",draft.base_url.trim_end_matches('/'))).json(&serde_json::json!({"model":copied,"keep_alive":0,"stream":false})).send().await.map_err(|e|e.to_string())?.error_for_status().map_err(|e|e.to_string())?.json().await.map_err(|e|e.to_string())?;
                        if let Some(e)=result["error"].as_str(){return Err(e.to_owned());}Ok(())
                    });busy.set(true);*feedback.borrow_mut()=format!("{} {name}…",if removing{"Unloading"}else{"Pulling"});w.refresh();
                    let (busy,feedback,resident,handle)=(busy.clone(),feedback.clone(),resident.clone(),w.window_handle());let progress=progress.clone();progress.set(0);c.spawn(async move|c|{
                        while rx.changed().await.is_ok(){let (msg,pct)=rx.borrow_and_update().clone();let _=handle.update(c,|_,w,_|{progress.set(pct);*feedback.borrow_mut()=msg;w.refresh();});}
                        progress.set(0);let res=job.await.map_err(|e|e.to_string()).and_then(|v|v);let _=handle.update(c,|_,w,_|{
                        busy.set(false);*feedback.borrow_mut()=match res{Ok(())=>{if removing{resident.borrow_mut().retain(|(n,_)|n!=&name);}format!("✓ {name}")},Err(e)=>e};w.refresh();});
                    }).detach();
                })
            };
            body=body.child(mgmt("pull-model".into(),"Pull model".into(),None));
            for (name,bytes) in resident.borrow().iter(){body=body.child(mgmt(format!("unload-{name}"),format!("Unload {name} · {} MiB VRAM",bytes/1048576),Some(name.clone())));}
        }
        let reset=active.clone();
        let (save_preset,save_routing,save_fallbacks,save_auth,save_header)=(active.clone(),routing.clone(),fallbacks.clone(),auth.clone(),header.clone());
        let save_catalog=discovered.clone();
        if let Some(error) = settings_error.borrow().as_ref() {
            body = body.child(Label::new(error.clone()).text_color(Theme::global(cx).danger));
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
        let profile=profile.clone();
        dialog
            .title(div().h_flex().gap_2().items_center().child(tr(cx,if local{"Ollama connection"}else{"Online provider settings"})).when(local,|row|row.child(div().rounded_full().px_2().text_xs().text_color(status_color).child(if refreshing.get(){"● Checking"}else if status.starts_with('✓'){"● Connected"}else{"● Offline"}))))
            .child(div().id("connection-fields").max_h(px(440.)).overflow_y_scroll().child(body))
            .footer(
                div()
                    .h_flex()
                    .gap_2().w_full().child(Button::new("reset-provider").label("Reset defaults").ghost().on_click(move|_,w,c|apply_preset(&reset,w,c))).child(div().flex_1())
                    .child(
                        Button::new("research-settings-cancel")
                            .label(tr(cx, "Cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("research-settings-save")
                            .label(tr(cx,"Save Settings"))
                            .primary()
                            .on_click(move |_, window, cx| {
                                let provider_name = save_provider_name.read(cx).value().trim().to_owned();
                                let endpoint = save_endpoint.read(cx).value().trim().to_owned();
                                let models_endpoint = save_models_endpoint.read(cx).value().trim().to_owned();
                                let api_key = save_api_key.read(cx).value().trim().to_owned();
                                if !forms::valid_url(&endpoint) || (!models_endpoint.is_empty() && !forms::valid_url(&models_endpoint))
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
                                    ADD_PROVIDER_OPTION,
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
                                if save_auth.borrow().as_str()=="Custom Header" && rig_reqwest::reqwest::header::HeaderName::from_bytes(save_header.read(cx).value().trim().as_bytes()).is_err(){
                                    *save_error.borrow_mut()=Some("Enter a valid header name.".into());window.refresh();return;
                                }
                                let new_secret = if !api_key.is_empty() { Some(api_key)
                                } else if clear_key.get() || endpoint != profile.base_url || models_endpoint != profile.models_endpoint {
                                    Some(String::new())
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
                                    let mut settings=panel.settings.clone();
                                    if save_is_new {
                                        settings.online_providers.push(ProviderSettings::online(
                                            provider_name.clone(),
                                            save_provider_id.clone(),
                                        ));
                                        settings.selected_online_provider_id = save_provider_id.clone();
                                        settings.provider = Provider::OpenAi;
                                    }
                                    let profile = provider_settings_mut_by_id(
                                        &mut settings,
                                        &save_provider_id,
                                    )
                                    .ok_or_else(|| "The selected provider no longer exists.".to_owned())?;
                                    profile.name = if save_provider_id == "ollama" {
                                        format!("{save_preset} (local)")
                                    } else {
                                        provider_name
                                    };
                                    if endpoint!=profile.base_url || models_endpoint!=profile.models_endpoint { profile.model_catalog.clear();profile.limits.clear();profile.output_defaults.clear(); }
                                    if profile.preset!=save_preset && profile.preset!="" || save_is_new{
                                        profile.selected_model=String::new();
                                    }

                                    if let Some((url,list,models))=save_catalog.borrow().as_ref() {
                                        if *url==endpoint && *list==models_endpoint {profile.model_catalog=models.names.clone();profile.limits=models.limits.clone();profile.output_defaults=models.output_defaults.clone();}
                                    }
                                    profile.preset=save_preset.clone();profile.routing=save_routing.borrow().clone();profile.fallbacks=save_fallbacks.get();profile.auth=save_auth.borrow().clone();profile.auth_header=save_header.read(cx).value().trim().into();
                                    if profile.selected_model.is_empty(){if let Some(first)=profile.model_catalog.first(){profile.selected_model=first.clone();}}
                                    profile.base_url = endpoint;
                                    profile.models_endpoint = models_endpoint;
                                    profile.requires_session_id = save_preset=="OpenCode Go" && require_session_id.get();

                                    if let Some(secret) = new_secret {
                                        profile.api_key = secret;
                                    }
                                    persist_research_settings(&panel.services, &settings)?;
                                    panel.cancel_load();panel.provider=settings.provider;panel.settings=settings;Ok(())
                                });
                                match result {
                                    Ok(()) => {
                                        save_error.borrow_mut().take();
                                        let _ = save_panel.update(cx, |panel, cx| {
                                            panel.model_catalog = initial_model_catalog(
                                                panel.provider,
                                                &panel.settings,
                                            );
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
                                        if secret_saved {let _=save_provider_secret(&services,&save_provider_id,&current_secret);}
                                        *save_error.borrow_mut() = Some(error);
                                        window.refresh();
                                    }
                                }
                            }),
                    ),
            )
    });
}

#[derive(Clone, Debug)]
struct Message {
    id: Option<String>,
    role: &'static str,
    text: String,
    thinking: String,
    attachment: Option<(String, String)>,
    attachments: Vec<StoredAttachment>,
    calls: Vec<ToolCallView>,
    results: Vec<ToolResultView>,
    marker: bool,
    compacted: bool,
    partial: bool,
    unavailable: bool,
}

impl From<ChatMessage> for Message {
    fn from(message: ChatMessage) -> Self {
        Self {
            id: message.id,
            role: message.role,
            text: message.text,
            thinking: message.thinking,
            attachment: None,
            attachments: message.attachments,
            calls: message.calls,
            results: message.results,
            marker: message.marker,
            compacted: message.compacted,
            partial: message.partial,
            unavailable: message.unavailable,
        }
    }
}

#[derive(Clone, Copy)]
enum ForkAction {
    FromHere,
    EditAndResend,
    Retry,
}

/// UI state held per chat while its window is open.
struct ChatSession {
    draft: String,
    messages: Vec<Message>,
    attachments: Vec<Arc<Attachment>>,
    queued_prompts: VecDeque<(u64, ResearchPrompt)>,
    activity: Vec<String>,
    history_summary: Option<CompactionSummary>,
    compacted_messages: usize,
    title: String,
    parent: Option<String>,
    archived: bool,
    scroll: ScrollHandle,
}

impl Default for ChatSession {
    fn default() -> Self {
        Self {
            draft: String::new(),
            messages: Vec::new(),
            attachments: Vec::new(),
            queued_prompts: VecDeque::new(),
            activity: Vec::new(),
            history_summary: None,
            compacted_messages: 0,
            title: String::new(),
            parent: None,
            archived: false,
            scroll: ScrollHandle::new(),
        }
    }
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

#[derive(Clone)]
struct ResearchPrompt {
    text: String,
    attachments: Vec<Arc<Attachment>>,
}

impl Attachment {
    fn from_stored(stored: &StoredAttachment) -> Option<Arc<Self>> {
        let content = if let Some(text) = &stored.text {
            AttachmentContent::Text(text.clone())
        } else {
            AttachmentContent::Png(stored.png.clone()?)
        };
        Some(Arc::new(Self { name: stored.name.clone(), content }))
    }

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
    load_request: Option<tokio::task::AbortHandle>,
    loading_model: Option<(String, std::time::Instant)>,
    load_generation: u64,
    catalog_generation: u64,
    session_id: String,
    provider: Provider,
    settings: ResearchSettings,
    model_catalog: Vec<String>,
    storage: Option<ChatStorage>,
    scope_key: String,
    active_chat: Option<String>,
    chat_sessions: HashMap<String, ChatSession>,
    chat_list: Vec<ChatSummary>,
    chat_list_error: Option<String>,
    chat_list_generation: u64,
    archive_open: bool,
    rewind_through: Option<usize>,
    open_generation: u64,
    chat_title: String,
    chat_parent: Option<String>,
    chat_archived: bool,
    running_chat: Option<String>,
    current_attempt: Option<AttemptRecord>,
    current_usage: Option<serde_json::Value>,
    recoverable_attempts: Vec<AttemptRecord>,
    messages: Vec<Message>,
    message_scroll: ScrollHandle,
    expanded_thinking: bool,
    history_summary: Option<CompactionSummary>,
    compacted_messages: usize,
    attachments: Vec<Arc<Attachment>>,
    queued_prompts: VecDeque<(u64, ResearchPrompt)>,
    next_prompt_id: u64,
    run_generation: u64,
    activity: Vec<String>,
    status: Option<String>,
    status_generation: u64,
    model_progress: Option<ModelFetchProgress>,
    busy: bool,
    saving: bool,
    allow_new_notes: bool,
    allow_web: bool,
    run: Option<tokio::task::JoinHandle<()>>,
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
        let model_catalog = initial_model_catalog(provider, &settings);
        let space = services
            .claims
            .space_for_window(&state.read(cx).window_label().to_owned());
        let scope_key = scope_key(space.as_deref());
        let storage = match ChatStorage::open(&services.context, space.as_deref()) {
            Ok(storage) => Some(storage),
            Err(error) => {
                let status = error;
                let panel = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    let _ = panel.update(cx, |panel, cx| panel.set_status(status, cx));
                })
                .detach();
                None
            }
        };
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .submit_on_enter(true)
                .default_value("")
        });
        let panel = cx.entity().downgrade();
        let composer_handle = window.window_handle();
        let composer_subscription = cx.subscribe(&composer, move |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
            if !matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                return;
            }
            let panel = panel.clone();
            after_window_action(cx, composer_handle, move |window, cx| {
                if let Some(panel) = panel.upgrade() {
                    panel.update(cx, |panel, cx| panel.submit_prompt(window, cx));
                }
            });
        });
        let research_panel = Self {
            state,
            services,
            platform,
            composer,
            load_request: None,
            loading_model: None,
            load_generation: 0,
            catalog_generation: 0,
            session_id: new_research_session_id(),
            provider,
            settings,
            model_catalog,
            storage,
            scope_key,
            active_chat: None,
            chat_sessions: HashMap::new(),
            chat_list: Vec::new(),
            chat_list_error: None,
            chat_list_generation: 0,
            archive_open: false,
            rewind_through: None,
            open_generation: 0,
            chat_title: tr(cx, "New chat").to_owned(),
            chat_parent: None,
            chat_archived: false,
            running_chat: None,
            current_attempt: None,
            current_usage: None,
            recoverable_attempts: Vec::new(),
            messages: Vec::new(),
            message_scroll: ScrollHandle::new(),
            expanded_thinking: false,
            history_summary: None,
            compacted_messages: 0,
            attachments: Vec::new(),
            queued_prompts: VecDeque::new(),
            next_prompt_id: 0,
            run_generation: 0,
            activity: Vec::new(),
            status: None,
            status_generation: 0,
            model_progress: None,
            busy: false,
            saving: false,
            allow_new_notes: false,
            allow_web: false,
            run: None,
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
        {
            let panel = cx.entity().downgrade();
            let handle = window.window_handle();
            cx.spawn(async move |_, cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = panel.update(cx, |panel, cx| {
                        panel.refresh_chat_list(cx);
                        panel.restore_last_chat(window, cx);
                    });
                });
            })
            .detach();
        }
        research_panel
    }

    // Chat lifetime and scope ------------------------------------------------

    fn current_space(&self, cx: &App) -> Option<String> {
        let window = self.state.read(cx).window_label().to_owned();
        self.services.claims.space_for_window(&window)
    }

    /// A Space change detaches this pane from the old chat and storage before
    /// any tool or model context can be reused.
    pub(super) fn sync_scope(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = scope_key(self.current_space(cx).as_deref());
        if key == self.scope_key {
            return;
        }
        if self.busy {
            self.stop_run(cx);
            self.busy = false;
            self.running_chat = None;
        }
        if let Some(id) = self.active_chat.take() {
            self.capture_session(&id, cx);
        }
        self.chat_sessions.clear();
        self.chat_list.clear();
        self.chat_list_error = None;
        self.scope_key = key;
        let space = self.current_space(cx);
        self.storage = match ChatStorage::open(&self.services.context, space.as_deref()) {
            Ok(storage) => Some(storage),
            Err(error) => {
                self.set_status(error, cx);
                None
            }
        };
        self.clear_chat_state(window, cx);
        self.refresh_chat_list(cx);
        self.restore_last_chat(window, cx);
    }

    pub(super) fn refresh_chat_list(&mut self, cx: &mut Context<Self>) {
        self.chat_list_generation = self.chat_list_generation.wrapping_add(1);
        let generation = self.chat_list_generation;
        let Some(storage) = self.storage.clone() else {
            self.chat_list.clear();
            return;
        };
        let panel = cx.entity().downgrade();
        let list = cx.background_executor().spawn(async move { storage.list() });
        cx.spawn(async move |_, cx| {
            let result = list.await;
            let _ = panel.update(cx, |panel, cx| {
                if panel.chat_list_generation != generation {
                    return;
                }
                match result {
                    Ok(list) => {
                        panel.chat_list = list.chats;
                        panel.chat_list_error = list.errors.first().cloned();
                    }
                    Err(error) => {
                        panel.chat_list.clear();
                        panel.chat_list_error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn restore_last_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(storage) = self.storage.clone() else {
            return;
        };
        let Some(id) = storage.last_opened() else {
            self.create_new_chat(window, cx);
            return;
        };
        self.open_chat(&id, window, cx);
    }

    fn create_new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            self.set_status(tr(cx, "Stop the current run before starting a new chat.").to_owned(), cx);
            return;
        }
        let Some(storage) = self.storage.clone() else {
            return;
        };
        if let Some(id) = self.active_chat.take() {
            self.capture_session(&id, cx);
        }
        self.clear_chat_state(window, cx);
        let generation = self.open_generation.wrapping_add(1);
        self.open_generation = generation;
        if let Err(error) = storage.set_last_opened(None) {
            self.set_status(error, cx);
        }
        cx.notify();
    }

    pub(super) fn open_chat(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_chat.as_deref() == Some(id) {
            return;
        }
        if self.busy {
            self.stop_run(cx);
            self.busy = false;
            self.running_chat = None;
        }
        if let Some(old) = self.active_chat.take() {
            self.capture_session(&old, cx);
        }
        self.active_chat = Some(id.to_owned());
        self.clear_chat_state(window, cx);
        let generation = self.open_generation.wrapping_add(1);
        self.open_generation = generation;
        if let Some(session) = self.chat_sessions.remove(id) {
            self.apply_session(session, window, cx);
        }
        let Some(storage) = self.storage.clone() else {
            return;
        };
        let id = id.to_owned();
        let panel = cx.entity().downgrade();
        let load = cx.background_executor().spawn(async move { storage.open_snapshot(&id).map(|snapshot| (id, snapshot)) });
        cx.spawn(async move |_, cx| {
            let result = load.await;
            let _ = panel.update(cx, |panel, cx| {
                match result {
                    Ok((id, snapshot)) => panel.finish_open_chat(&id, Some(snapshot), generation, cx),
                    Err(error) if panel.open_generation == generation => panel.set_status(error, cx),
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    fn finish_open_chat(
        &mut self,
        id: &str,
        snapshot: Option<ChatSnapshot>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if generation != self.open_generation || self.active_chat.as_deref() != Some(id) {
            return;
        }
        match snapshot {
            Some(snapshot) => {
                self.apply_snapshot(snapshot);
                if let Some(storage) = &self.storage {
                    let _ = storage.set_last_opened(Some(id));
                }
                self.refresh_chat_list(cx);
            }
            None => self.set_status(tr(cx, "This chat could not be opened.").to_owned(), cx),
        }
        cx.notify();
    }

    /// Sending is always enough to start a conversation: when no chat is
    /// loaded, create an empty one for this Space before dispatching.
    fn ensure_chat(&mut self, cx: &mut Context<Self>) -> bool {
        if self.active_chat.is_some() && self.storage.is_some() {
            return true;
        }
        let Some(storage) = self.storage.clone() else {
            self.set_status(
                tr(cx, "Research chat storage is unavailable.").to_owned(),
                cx,
            );
            return false;
        };
        match storage
            .create("")
            .and_then(|id| storage.snapshot(&id).map(|snapshot| (id, snapshot)))
        {
            Ok((id, snapshot)) => {
                self.active_chat = Some(id.clone());
                self.apply_snapshot(snapshot);
                let _ = storage.set_last_opened(Some(&id));
                self.refresh_chat_list(cx);
                true
            }
            Err(error) => {
                self.set_status(error, cx);
                false
            }
        }
    }

    fn clear_chat_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rewind_through = None;
        self.messages.clear();
        self.attachments.clear();
        self.queued_prompts.clear();
        self.activity.clear();
        self.history_summary = None;
        self.compacted_messages = 0;
        self.recoverable_attempts.clear();
        self.chat_title = tr(cx, "New chat").to_owned();
        self.chat_parent = None;
        self.chat_archived = false;
        self.current_attempt = None;
        self.current_usage = None;
        self.composer.update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn capture_session(&mut self, id: &str, cx: &App) {
        self.chat_sessions.insert(
            id.to_owned(),
            ChatSession {
                draft: self.composer.read(cx).value().to_string(),
                messages: self.messages.clone(),
                attachments: self.attachments.clone(),
                queued_prompts: self.queued_prompts.clone(),
                activity: self.activity.clone(),
                history_summary: self.history_summary.clone(),
                compacted_messages: self.compacted_messages,
                title: self.chat_title.clone(),
                parent: self.chat_parent.clone(),
                archived: self.chat_archived,
                scroll: self.message_scroll.clone(),
            },
        );
    }

    fn apply_session(&mut self, session: ChatSession, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |input, cx| input.set_value(session.draft, window, cx));
        self.messages = session.messages;
        self.attachments = session.attachments;
        self.queued_prompts = session.queued_prompts;
        self.activity = session.activity;
        self.history_summary = session.history_summary;
        self.compacted_messages = session.compacted_messages;
        self.chat_title = session.title;
        self.chat_parent = session.parent;
        self.chat_archived = session.archived;
        self.message_scroll = session.scroll;
    }

    fn apply_snapshot(&mut self, snapshot: ChatSnapshot) {
        self.rewind_through = None;
        self.chat_title = snapshot.meta.title.clone();
        self.chat_parent = snapshot.meta.parent.clone();
        self.chat_archived = snapshot.meta.archived;
        self.messages = snapshot.messages.into_iter().map(Message::from).collect();
        self.history_summary = (!snapshot.summary.text.is_empty()).then_some(snapshot.summary);
        self.compacted_messages = snapshot.compacted_messages;
        self.recoverable_attempts = snapshot.meta.attempts.into_iter().filter(|attempt| {
            matches!(attempt.state, AttemptState::Failed | AttemptState::Interrupted | AttemptState::Unresolved)
        }).collect();
        if let Some(model) = snapshot.meta.model.filter(|model| !model.is_empty()) {
            let settings = &mut self.settings;
            let provider = settings.provider_mut(self.provider);
            if model_catalog_contains(&self.model_catalog, &model) || provider.selected_model == model {
                provider.selected_model = model;
            }
        }
    }

    fn rename_chat(&mut self, id: String, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(storage) = self.storage.clone() else {
            return;
        };
        let initial = display_chat_title(cx, title);
        let panel = cx.entity().downgrade();
        text_prompt(
            window,
            cx,
            "Rename chat",
            "Chat title",
            &initial,
            move |title, _, cx| {
                if title.is_empty() {
                    return Err("Enter a chat title.".to_owned());
                }
                let title = title.to_owned();
                let storage = storage.clone();
                let panel = panel.clone();
                let id_for_ui = id.clone();
                let title_for_ui = title.clone();
                cx.spawn(async move |cx| {
                    let result =
                        storage.update_meta(&id_for_ui, |meta| meta.title = title_for_ui.clone());
                    let _ = panel.update(cx, |panel, cx| {
                        match result {
                            Ok(()) => {
                                if panel.active_chat.as_deref() == Some(id_for_ui.as_str()) {
                                    panel.chat_title = title_for_ui;
                                }
                                panel.refresh_chat_list(cx);
                            }
                            Err(error) => panel.set_status(error, cx),
                        }
                    });
                })
                .detach();
                Ok(())
            },
        );
    }

    fn set_chat_archived(&mut self, id: String, archived: bool, cx: &mut Context<Self>) {
        let Some(storage) = self.storage.clone() else {
            return;
        };
        let panel = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = storage.update_meta(&id, |meta| meta.archived = archived);
            let _ = panel.update(cx, |panel, cx| {
                match result {
                    Ok(()) => {
                        if panel.active_chat.as_deref() == Some(id.as_str()) {
                            panel.chat_archived = archived;
                        }
                        panel.refresh_chat_list(cx);
                    }
                    Err(error) => panel.set_status(error, cx),
                }
            });
        })
        .detach();
    }

    fn confirm_delete_chat(&self, id: String, title: String, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.entity().downgrade();
        let scope = self.scope_key.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let panel = panel.clone();
            let id = id.clone();
            let scope = scope.clone();
            dialog
                .title(tr(cx, "Delete chat"))
                .child(Label::new(title.clone()))
                .child(Label::new(tr(cx, "This permanently deletes the chat and its transcript.")))
                .footer(div().h_flex().justify_end().gap_2()
                    .child(Button::new("cancel-chat-delete")
                        .label(tr(cx, "Cancel"))
                        .on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("confirm-chat-delete")
                        .label(tr(cx, "Delete"))
                        .primary()
                        .on_click(move |_, window, cx| {
                            let _ = panel.update(cx, |panel, cx| {
                                if panel.scope_key == scope {
                                    panel.delete_chat(id.clone(), window, cx);
                                }
                            });
                            window.close_dialog(cx);
                        })))
        });
    }

    fn delete_chat(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(storage) = self.storage.clone() else { return };
        let handle = window.window_handle();
        let scope = self.scope_key.clone();
        let panel = cx.entity().downgrade();
        let work = cx.background_executor().spawn(async move {
            let result = storage.delete(&id);
            (id, result)
        });
        cx.spawn(async move |_, cx| {
            let (id, result) = work.await;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = panel.update(cx, |panel, cx| {
                    if panel.scope_key != scope {
                        return;
                    }
                    match result {
                        Ok(()) => {
                            panel.chat_sessions.remove(&id);
                            panel.chat_list.retain(|chat| chat.id != id);
                            if panel.active_chat.as_deref() == Some(id.as_str()) {
                                panel.active_chat = None;
                                panel.open_generation = panel.open_generation.wrapping_add(1);
                                panel.clear_chat_state(window, cx);
                                panel.clear_status(cx);
                            }
                            panel.refresh_chat_list(cx);
                        }
                        Err(error) => {
                            panel.chat_list_error = Some(error);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    // Run reconciliation ------------------------------------------------------

    fn reconcile(
        &mut self,
        chat_id: &str,
        attempt: &AttemptRecord,
        state: AttemptState,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(storage) = self.storage.clone() else {
            self.busy = false;
            self.running_chat = None;
            return;
        };
        let scope = self.scope_key.clone();
        let generation = self.run_generation;
        let usage = self.current_usage.clone();
        let run = self.run.take();
        let panel = cx.entity().downgrade();
        let id = chat_id.to_owned();
        let attempt = attempt.clone();
        let work = cx.background_executor().spawn(async move {
            if let Some(run) = run {
                let _ = run.await;
            }
            let meta = storage.meta(&id)?;
            let answer_id = match meta.attempts.iter().find(|saved| saved.id == attempt.id) {
                Some(saved) => storage.committed_answer(&id, saved)?,
                None => None,
            };
            let state = if answer_id.is_some() { AttemptState::Completed } else { state };
            let partial = if state == AttemptState::Completed { "" } else { &attempt.partial };
            storage.finish_attempt(
                &id, &attempt.id, state, partial, error.as_deref(), usage, answer_id.as_deref(),
            )?;
            storage.snapshot(&id).map(|snapshot| (snapshot, state, error))
        });
        let id = chat_id.to_owned();
        cx.spawn(async move |_, cx| {
            let result = work.await;
            let _ = panel.update(cx, |panel, cx| {
                if panel.scope_key == scope
                    && panel.run_generation == generation
                    && panel.active_chat.as_deref() == Some(id.as_str())
                {
                    panel.finish_reconcile(result, cx);
                }
            });
        })
        .detach();
    }

    fn finish_reconcile(
        &mut self,
        result: Result<(ChatSnapshot, AttemptState, Option<String>), String>,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        self.running_chat = None;
        self.activity.clear();
        self.current_attempt = None;
        self.current_usage = None;
        let status = match result {
            Ok((snapshot, state, error)) => {
                self.apply_snapshot(snapshot);
                error.unwrap_or_else(|| match state {
                    AttemptState::Completed => tr(cx, "Research complete").to_owned(),
                    AttemptState::Interrupted => tr(cx, "Stopped. Partial output is preserved.").to_owned(),
                    _ => tr(cx, "The run failed before Rig saved the conversation.").to_owned(),
                })
            }
            Err(error) => error,
        };
        self.set_status(status, cx);
        self.refresh_chat_list(cx);
        cx.notify();
    }

    // Branching ---------------------------------------------------------------

    fn rewind_preview(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(at) = self.messages.iter().position(|message| message.id.as_deref() == Some(id))
        else {
            return;
        };
        self.rewind_through = Some(at);
        self.set_status(
            tr(cx, "Earlier committed state (read-only). Fork from here to continue.").to_owned(),
            cx,
        );
        cx.notify();
    }

    fn fork_from_message(
        &mut self,
        id_text: String,
        action: ForkAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            self.set_status(tr(cx, "Stop the current run before branching.").to_owned(), cx);
            return;
        }
        let Ok(id) = id_text.parse::<MessageId>() else {
            self.set_status(tr(cx, "This message has no usable fork boundary.").to_owned(), cx);
            return;
        };
        let (Some(source), Some(storage)) = (self.active_chat.clone(), self.storage.clone()) else {
            return;
        };
        let conversation = match storage.conversation(&source) {
            Ok(conversation) => conversation,
            Err(error) => {
                self.set_status(error, cx);
                return;
            }
        };
        let Some(at) = conversation.index_of(id) else {
            self.set_status(tr(cx, "The saved chat no longer holds this message.").to_owned(), cx);
            return;
        };
        let (through, replay) = match action {
            ForkAction::FromHere => (Some(id), None),
            ForkAction::EditAndResend | ForkAction::Retry => {
                let Some((user_index, user_id)) = (0..=at).rev().find_map(|index| {
                    conversation
                        .id(index)
                        .filter(|_| {
                            matches!(conversation.messages().get(index).map(AsRef::as_ref),
                                Some(RigMessage::User { content })
                                if content.iter().any(|part| !matches!(part, UserContent::ToolResult(_))))
                        })
                        .map(|id| (index, id))
                }) else {
                    self.set_status(tr(cx, "No user turn is available before this message.").to_owned(), cx);
                    return;
                };
                let cut = user_index.checked_sub(1).and_then(|previous| conversation.id(previous));
                let ui = self.messages.iter().find(|message| {
                    message.id.as_deref() == Some(&user_id.to_string())
                });
                let replay = ui.map(|message| {
                    let text = message
                        .attachment
                        .as_ref()
                        .map(|(_, text)| text.clone())
                        .unwrap_or_else(|| message.text.clone());
                    let attachments = message
                        .attachments
                        .iter()
                        .filter_map(Attachment::from_stored)
                        .collect();
                    ResearchPrompt { text, attachments }
                });
                (cut, replay)
            }
        };
        if matches!(action, ForkAction::EditAndResend | ForkAction::Retry) && replay.is_none() {
            self.set_status(tr(cx, "The original prompt is no longer available.").to_owned(), cx);
            return;
        }
        let title = format!("{} · {}", self.chat_title, tr(cx, "branch"));
        let scope = self.scope_key.clone();
        let open_generation = self.open_generation;
        let panel = cx.entity().downgrade();
        let handle = window.window_handle();
        cx.spawn(async move |_, cx| {
            let result = storage
                .fork(&source, through, &title)
                .and_then(|branch| storage.snapshot(&branch).map(|snapshot| (branch, snapshot)));
            let _ = handle.update(cx, |_, window, cx| {
                let _ = panel.update(cx, |panel, cx| {
                    if panel.scope_key != scope
                        || panel.open_generation != open_generation
                        || panel.active_chat.as_deref() != Some(source.as_str())
                        || panel.busy
                    {
                        return;
                    }
                    match result {
                        Ok((branch, snapshot)) => {
                            panel.capture_session(&source, cx);
                            let generation = panel.open_generation.wrapping_add(1);
                            panel.open_generation = generation;
                            panel.active_chat = Some(branch.clone());
                            panel.clear_chat_state(window, cx);
                            panel.finish_open_chat(&branch, Some(snapshot), generation, cx);
                            if let Some(replay) = replay {
                                match action {
                                    ForkAction::EditAndResend => {
                                        panel.attachments = replay.attachments;
                                        panel.composer.update(cx, |input, cx| {
                                            input.set_value(replay.text.clone(), window, cx)
                                        });
                                        panel.set_status(
                                            tr(cx, "Edit the prompt, then send it in the branch.").to_owned(),
                                            cx,
                                        );
                                    }
                                    ForkAction::Retry => {
                                        let _ = panel.start_run(&replay, window, cx);
                                    }
                                    ForkAction::FromHere => {}
                                }
                            }
                        }
                        Err(error) => panel.set_status(error, cx),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn provider_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        use gpui_kit::component::menu::PopupMenuItem;

        let selected = selected_provider_label(&self.settings, self.provider, cx);
        let label = tr(cx, "Choose provider");
        let trigger = Button::new("research-provider")
            .ghost()
            .compact()
            .w_full()
            .min_w_0()
            .disabled(self.busy)
            .accessibility_label(label)
            .child(floating::trigger_label(selected.clone()));
        let panel = cx.entity().downgrade();
        let rows = provider_items(&self.settings, cx);
        let picker = if self.busy {
            trigger.into_any_element()
        } else {
            trigger
                .floating_dropdown(move |mut menu, window, cx| {
                    menu = menu.min_w(window.rem_size() * 11.25);
                    for selection in &rows {
                        let panel = panel.clone();
                        let selection = selection.clone();
                        let is_settings = selection == tr(cx, PROVIDER_SETTINGS_OPTION);
                        let item =
                            PopupMenuItem::new(selection.clone()).checked(selection == selected);
                        let item = if is_settings {
                            item.icon(tabler!("settings"))
                        } else {
                            item
                        };
                        menu = menu.item(item.on_click(move |_, window, cx| {
                            let (panel, selection) = (panel.clone(), selection.clone());
                            window.defer(cx, move |window, cx| {
                                if let Some(panel) = panel.upgrade() {
                                    Self::choose_provider_item(panel, &selection, window, cx);
                                }
                            });
                        }));
                    }
                    menu.scrollable(true)
                })
                .fill_width()
                .into_any_element()
        };
        div()
            .w(rems(11.25))
            .max_w(relative(0.72))
            .min_w_0()
            .child(picker)
            .into_any_element()
    }

    fn choose_provider_item(
        panel: Entity<Self>,
        selection: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        let current = panel.read(cx);
        if current.busy {
            return;
        }
        if selection == tr(cx, PROVIDER_SETTINGS_OPTION) {
            let provider_id = current.settings.provider(current.provider).id.clone();
            open_provider_settings(panel, Some(provider_id), window, cx);
        } else if selection == tr(cx, ADD_PROVIDER_OPTION) {
            open_provider_settings(panel, None, window, cx);
        } else if selection == selected_provider_label(&current.settings, Provider::Ollama, cx) {
            panel.update(cx, |panel, cx| {
                panel.choose_provider(Provider::Ollama, None, window, cx)
            });
        } else if let Some(id) = current
            .settings
            .online_providers
            .iter()
            .find(|provider| provider.name == selection)
            .map(|provider| provider.id.clone())
        {
            panel.update(cx, |panel, cx| {
                panel.choose_provider(Provider::OpenAi, Some(&id), window, cx)
            });
        }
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
        if !provider_settings.native() && provider_settings.models_endpoint.trim().is_empty() {
            self.model_catalog = initial_model_catalog(provider, &self.settings);
            cx.notify();
            return;
        }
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
                    let discovery = remote_models.unwrap_or_default();
                    let mut catalog = discovery.names;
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
                        if remote_error.is_none() {
                            profile.limits = discovery.limits;
                            profile.output_defaults = discovery.output_defaults;
                        }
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

    fn submit_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().trim().to_owned();
        if text.is_empty() || self.saving || self.rewind_through.is_some() {
            return;
        }

        let prompt = ResearchPrompt {
            text,
            attachments: self.attachments.clone(),
        };
        if self.busy {
            self.next_prompt_id = self.next_prompt_id.wrapping_add(1);
            self.queued_prompts.push_back((self.next_prompt_id, prompt));
        } else if !self.start_run(&prompt, window, cx) {
            return;
        }

        self.composer
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.composer.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn start_queued_prompt(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving || self.rewind_through.is_some() {
            return;
        }
        if let Some(queued) = self.queued_prompts.remove(index) {
            if self.busy {
                self.stop_run(cx);
            }
            if !self.start_run(&queued.1, window, cx) {
                self.queued_prompts.insert(index, queued);
            }
            cx.notify();
        }
    }

    fn start_run(
        &mut self,
        draft: &ResearchPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let typed_prompt = &draft.text;
        let model_name = self.settings.provider(self.provider).selected_model.clone();
        if model_name.is_empty() {
            self.set_status(tr(cx, "Enter a model name.").to_owned(), cx);
            cx.notify();
            return false;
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
            .cloned()
            .unwrap_or_default();
        let native = self.provider == Provider::Ollama && provider_settings.native();
        let transport = if native {
            Provider::Ollama
        } else {
            Provider::OpenAi
        };
        let headers = match provider_settings.headers() {
            Ok(headers) => headers,
            Err(e) => {
                self.set_status(e, cx);
                return false;
            }
        };
        let provider_options = ProviderOptions {
            allow_web: self.allow_web,
            headers,
            compatible_local: self.provider == Provider::Ollama && !native,
            routing: (provider_settings.preset == "OpenRouter")
                .then(|| provider_settings.routing.clone()),
            fallbacks: provider_settings.fallbacks,
            context: model_profile.context.or_else(|| {
                provider_settings
                    .limits
                    .get(&model_name)
                    .map(|&(context, _)| context)
                    .filter(|&context| context > 0)
            }),
            threshold: model_profile.threshold,
            reasoning: model_profile.reasoning,
            instructions: model_profile.instructions,
            stops: model_profile.stops,
            unlimited: model_profile.unlimited,
            base_url: provider_settings.base_url,
            api_key: if self.provider == Provider::Ollama
                && provider_settings.auth != "Bearer Token"
            {
                String::new()
            } else {
                provider_settings.api_key
            },
            session_id: (self.provider == Provider::OpenAi
                && provider_settings.requires_session_id)
                .then(|| self.session_id.clone()),
            temperature: model_profile.temperature,
            top_p: model_profile.top_p,
            max_tokens: (self.provider != Provider::OpenAi || !model_profile.use_provider_output)
                .then_some(model_profile.max_tokens),
            provider_output_default: provider_settings.output_defaults.get(&model_name).copied(),
            compaction_level: model_profile
                .compaction
                .unwrap_or(self.settings.compaction_level),
            local: native.then_some(model_profile.local),
            send_sampling: model_profile.send_sampling,
        };
        self.settings.provider_mut(self.provider).selected_model = model_name.clone();
        let _ = persist_research_settings(&self.services, &self.settings);

        if !self.model_catalog.is_empty()
            && !model_catalog_contains(&self.model_catalog, &model_name)
            && self
                .settings
                .provider(self.provider)
                .model_catalog
                .iter()
                .all(|available| available != &model_name)
        {
            self.set_status(
                tr(cx, "This saved model is unavailable. Select an available model to continue.")
                    .to_owned(),
                cx,
            );
            return false;
        }
        if !self.ensure_chat(cx) {
            return false;
        }
        let (Some(chat_id), Some(storage)) = (self.active_chat.clone(), self.storage.clone()) else {
            return false;
        };

        // Rig keeps the log authoritative: the current user message carries
        // the prompt, text evidence and images, and Rig commits it with the
        // assistant turn and tool results only after a successful run.
        let mut content = vec![UserContent::text(prompt.clone())];
        if let Some((name, text)) = &prompt_attachment {
            content.push(file_attachment(name, text));
        }
        let stored_attachments: Vec<StoredAttachment> = draft
            .attachments
            .iter()
            .map(|attachment| match &attachment.content {
                AttachmentContent::Text(text) => StoredAttachment {
                    name: attachment.name.clone(),
                    text: Some(text.clone()),
                    png: None,
                },
                AttachmentContent::Png(bytes) => StoredAttachment {
                    name: attachment.name.clone(),
                    text: None,
                    png: Some(bytes.clone()),
                },
            })
            .collect();
        for attachment in &stored_attachments {
            match (&attachment.text, &attachment.png) {
                (Some(text), _) => content.push(file_attachment(&attachment.name, text)),
                (_, Some(bytes)) => content.push(UserContent::image_raw(
                    bytes.clone(),
                    Some(ImageMediaType::PNG),
                    Some(ImageDetail::Auto),
                )),
                _ => {}
            }
        }
        let message = RigMessage::User { content };
        let lease = match storage.acquire_lease(&chat_id) {
            Ok(lease) => lease,
            Err(error) => {
                self.set_status(error, cx);
                return false;
            }
        };
        let attempt = AttemptRecord::new(typed_prompt.clone(), stored_attachments.clone());
        if let Err(error) = storage.record_attempt(&chat_id, attempt.clone()) {
            self.set_status(error, cx);
            return false;
        }
        let _ = storage.update_meta(&chat_id, |meta| {
            meta.model = Some(model_name.clone());
            meta.provider = Some(
                if transport == Provider::Ollama { "ollama" } else { "online" }.to_owned(),
            );
            if meta.title.trim().is_empty() {
                meta.title = rig_memory::title_of(typed_prompt);
            }
        });
        if self.chat_title.trim().is_empty() {
            self.chat_title = rig_memory::title_of(typed_prompt);
        }
        self.messages.push(Message {
            id: None,
            role: "user",
            text: prompt_attachment.as_ref().map_or_else(
                || typed_prompt.clone(),
                |(name, _)| format!("Attached message: {name}"),
            ),
            thinking: String::new(),
            attachment: prompt_attachment.clone(),
            attachments: stored_attachments.into_iter().map(|item| item).collect(),
            calls: Vec::new(),
            results: Vec::new(),
            marker: false,
            compacted: false,
            partial: false,
            unavailable: false,
        });
        self.messages.push(Message {
            id: None,
            role: "assistant",
            text: String::new(),
            thinking: String::new(),
            attachment: None,
            attachments: Vec::new(),
            calls: Vec::new(),
            results: Vec::new(),
            marker: false,
            compacted: false,
            partial: false,
            unavailable: false,
        });
        self.activity.clear();
        self.clear_status(cx);
        self.busy = true;
        let attempt_id = attempt.id.clone();
        self.current_attempt = Some(attempt);
        self.current_usage = None;
        self.running_chat = Some(chat_id.clone());

        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let run = research_agent::start(
            self.services.clone(),
            transport,
            provider_options,
            model_name,
            self.state.read(cx).window_label().to_owned(),
            storage,
            chat_id.clone(),
            attempt_id,
            lease,
            message,
            self.allow_new_notes,
            sender,
        );
        self.run = Some(run);
        self.run_generation = self.run_generation.wrapping_add(1);
        let generation = self.run_generation;
        let panel = cx.entity().downgrade();
        let handle = window.window_handle();
        cx.spawn(async move |_, cx| {
            while let Some(event) = receiver.recv().await {
                let result = handle.update(cx, |_, window, cx| {
                    panel.update(cx, |panel, cx| {
                        if panel.run_generation != generation
                            || panel.running_chat.as_deref() != Some(chat_id.as_str())
                        {
                            return false;
                        }
                        panel.apply_event(event, window, cx);
                        true
                    })
                });
                if !matches!(result, Ok(Ok(true))) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
        true
    }

    fn stop_run(&mut self, cx: &mut Context<Self>) {
        self.run_generation = self.run_generation.wrapping_add(1);
        if let Some(run) = &self.run {
            run.abort();
        }
        self.activity.clear();
        let partial = self
            .messages
            .iter()
            .rev()
            .find(|message| message.role == "assistant")
            .map(|message| message.text.clone())
            .unwrap_or_default();
        if let Some(message) = self.messages.last_mut() {
            if message.role == "assistant" {
                message.partial = !partial.trim().is_empty();
            }
        }
        if let (Some(chat_id), Some(attempt)) =
            (self.running_chat.clone(), self.current_attempt.clone())
        {
            let mut attempt = attempt;
            attempt.partial = partial;
            self.current_attempt = Some(attempt.clone());
            self.reconcile(
                &chat_id,
                &attempt,
                AttemptState::Interrupted,
                None,
                cx,
            );
        } else {
            self.busy = false;
            self.running_chat = None;
            self.set_status(
                tr(cx, "Stopped. Partial output is preserved.").to_owned(),
                cx,
            );
        }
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
            self.attachments.push(Arc::new(Attachment {
                name,
                content: AttachmentContent::Text(text),
            }));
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
            self.attachments.push(Arc::new(Attachment {
                name,
                content: AttachmentContent::Png(bytes),
            }));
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

    fn apply_event(&mut self, event: AgentEvent, _window: &mut Window, cx: &mut Context<Self>) {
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
            AgentEvent::Thinking {
                text,
                starts_section,
            } => {
                if let Some(message) = self
                    .messages
                    .last_mut()
                    .filter(|message| message.role == "assistant")
                {
                    if starts_section && !message.thinking.trim().is_empty() {
                        message.thinking.push_str("\n\n");
                    }
                    message.thinking.push_str(&text);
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
            AgentEvent::LibraryUnavailable(message) => self.set_status(message, cx),
            AgentEvent::Committed { usage } => {
                self.current_usage = Some(usage);
            }
            AgentEvent::Finished(result) => {
                let (state, error) = match result {
                    Ok(warning) => (AttemptState::Completed, warning),
                    Err(error) => (
                        AttemptState::Failed,
                        Some(crate::locale::message(cx, &error)),
                    ),
                };
                if let (Some(chat_id), Some(mut attempt)) =
                    (self.running_chat.clone(), self.current_attempt.clone())
                {
                    attempt.partial = self.messages.last()
                        .filter(|message| message.role == "assistant")
                        .map(|message| message.text.clone())
                        .unwrap_or_default();
                    self.reconcile(&chat_id, &attempt, state, error, cx);
                } else {
                    self.busy = false;
                    self.running_chat = None;
                }
                self.activity.clear();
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

impl ResearchPanel {
    /// The scrollable transcript: one bubble per message.
    fn token_meter(&self, theme: &Theme, cx: &App) -> impl IntoElement + use<> {
        let config = self.settings.provider(self.provider);
        let model = &config.selected_model;
        let profile = config.model_profiles.get(model);
        let context = if self.provider == Provider::Ollama && config.native() {
            profile.map_or_else(
                || OllamaTuning::default().context_tokens,
                |profile| profile.local.context_tokens,
            )
        } else {
            profile
                .and_then(|profile| profile.context)
                .or_else(|| {
                    config
                        .limits
                        .get(model)
                        .map(|&(context, _)| context)
                        .filter(|&context| context > 0)
                })
                .unwrap_or(research_agent::DEFAULT_CONTEXT_WINDOW)
        }
        .max(1);
        let estimate = |text: &str| text.chars().count().div_ceil(4);
        let used = self
            .messages
            .iter()
            .skip(self.compacted_messages)
            .map(|message| {
                estimate(
                    message
                        .attachment
                        .as_ref()
                        .map_or(&message.text, |(_, text)| text),
                )
            })
            .sum::<usize>()
            + self
                .history_summary
                .as_ref()
                .map_or(0, |summary| estimate(&summary.text))
            + profile.map_or(0, |profile| estimate(&profile.instructions))
            + estimate(&self.composer.read(cx).value())
            + self
                .attachments
                .iter()
                .map(|attachment| match &attachment.content {
                    AttachmentContent::Text(text) => estimate(text),
                    AttachmentContent::Png(_) => 1024,
                })
                .sum::<usize>();
        let fraction = used as f32 / context as f32;
        let percent = (fraction * 100.).round() as u32;
        let tooltip = format!(
            "{} · {used} / {context} ({percent}%)",
            tr(cx, "Estimated context usage")
        );
        let fill = if fraction >= 1. {
            theme.danger
        } else {
            theme.accent
        };
        let track = theme.border;
        let ring = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                for (fraction, color) in [(1., track), (fraction.clamp(0., 1.), fill)] {
                    let segments = (fraction * 48.).ceil() as usize;
                    if segments == 0 {
                        continue;
                    }
                    let mut path = PathBuilder::stroke(px(3.));
                    let end = fraction * std::f32::consts::TAU;
                    for step in 0..=segments {
                        let angle = end * step as f32 / segments as f32;
                        let position =
                            bounds.center() + point(px(9.5 * angle.sin()), px(-9.5 * angle.cos()));
                        if step == 0 {
                            path.move_to(position);
                        } else {
                            path.line_to(position);
                        }
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color);
                    }
                }
            },
        )
        .size_full();
        div()
            .id("research-context-usage")
            .size(px(22.))
            .flex_shrink_0()
            .relative()
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
            })
            .child(div().absolute().inset_0().child(ring))
    }

    fn render_queued_prompts(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut stack = div()
            .id("research-queued-prompts")
            .v_flex()
            .flex_shrink_0()
            .gap_1();
        for (id, prompt) in &self.queued_prompts {
            let id = *id;
            let label = tr(cx, "Send now");
            stack = stack.child(
                div()
                    .id(("research-queued", id))
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .rounded_md()
                    .bg(theme.muted)
                    .px_2()
                    .py_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_sm()
                            .child(prompt.text.clone()),
                    )
                    .child(
                        Button::new(("research-send-queued", id))
                            .label(label)
                            .ghost()
                            .compact()
                            .flex_shrink_0()
                            .disabled(self.saving)
                            .tooltip(if self.busy {
                                tr(cx, "Interrupt the current reply and send this message")
                            } else {
                                label
                            })
                            .on_click(cx.listener(move |panel, _, window, cx| {
                                if let Some(index) = panel
                                    .queued_prompts
                                    .iter()
                                    .position(|(queued_id, _)| *queued_id == id)
                                {
                                    panel.start_queued_prompt(index, window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new(("research-remove-queued", id))
                            .icon(IconName::X)
                            .ghost()
                            .compact()
                            .flex_shrink_0()
                            .tooltip(tr(cx, "Remove queued message"))
                            .accessibility_label(tr(cx, "Remove queued message"))
                            .on_click(cx.listener(move |panel, _, _, cx| {
                                panel
                                    .queued_prompts
                                    .retain(|(queued_id, _)| *queued_id != id);
                                cx.notify();
                            })),
                    ),
            );
        }
        stack
    }

    fn render_messages(&self, theme: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        // Compare against the previous layout; the pending scroll uses the new layout.
        let remaining = self.message_scroll.max_offset().y + self.message_scroll.offset().y;
        if remaining <= px(1.) {
            self.message_scroll.scroll_to_bottom();
        }

        let mut messages = div()
            .id("research-messages")
            .v_flex()
            .flex_1()
            .min_h(px(0.))
            .gap_2()
            .p_3()
            .pr(px(16.))
            .overflow_y_scroll()
            .track_scroll(&self.message_scroll);
        let visible = &self.messages[..self.rewind_through.map_or(self.messages.len(), |at| at + 1)];
        let latest_user = visible
            .iter()
            .rposition(|message| message.role == "user");
        let latest_assistant = visible
            .iter()
            .rposition(|message| message.role == "assistant");
        for (index, message) in visible.iter().enumerate() {
            let show_icon = Some(index) == latest_user || Some(index) == latest_assistant;
            messages = messages.child(self.render_message(index, message, show_icon, theme, cx));
        }
        if self.rewind_through.is_none() {
            let composer_empty = self.composer.read(cx).value().trim().is_empty()
                && self.attachments.is_empty();
            for attempt in &self.recoverable_attempts {
                let id = attempt.id.clone();
                let label = match attempt.state {
                    AttemptState::Failed => tr(cx, "Failed message"),
                    AttemptState::Interrupted => tr(cx, "Interrupted message"),
                    _ => tr(cx, "Message delivery unconfirmed"),
                };
                let mut card = div()
                    .v_flex()
                    .gap_1()
                    .rounded_md()
                    .bg(theme.muted)
                    .px_3()
                    .py_2()
                    .text_sm()
                    .child(Label::new(label).text_color(theme.info))
                    .child(div().whitespace_normal().child(attempt.prompt.clone()));
                for attachment in &attempt.attachments {
                    card = card.child(Label::new(attachment.name.clone()).text_color(theme.muted_foreground));
                }
                if !attempt.partial.trim().is_empty() {
                    card = card
                        .child(Label::new(tr(cx, "Partial output")).text_color(theme.muted_foreground))
                        .child(div().whitespace_normal().child(attempt.partial.clone()));
                }
                messages = messages.child(card.child(
                    Button::new(SharedString::from(format!("research-recover-{id}")))
                        .label(tr(cx, "Use as draft"))
                        .ghost()
                        .compact()
                        .disabled(!composer_empty || self.busy)
                        .on_click(cx.listener(move |panel, _, window, cx| {
                            if panel.busy || !panel.composer.read(cx).value().trim().is_empty()
                                || !panel.attachments.is_empty()
                            {
                                return;
                            }
                            if let Some(attempt) = panel.recoverable_attempts.iter().find(|attempt| attempt.id == id) {
                                panel.attachments = attempt.attachments.iter().filter_map(Attachment::from_stored).collect();
                                panel.composer.update(cx, |input, cx| input.set_value(attempt.prompt.clone(), window, cx));
                                panel.composer.read(cx).focus_handle(cx).focus(window, cx);
                                cx.notify();
                            }
                        })),
                ));
            }
        }
        messages.when(self.rewind_through.is_some(), |messages| {
            messages.child(
                Button::new("research-exit-rewind")
                    .label(tr(cx, "Return to full conversation"))
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.rewind_through = None;
                        cx.notify();
                    })),
            )
        })
    }

    fn render_message(
        &self,
        index: usize,
        message: &Message,
        show_icon: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_user = message.role == "user";
        let mut bubble = div()
            .id(ElementId::Name(format!("research-message-{index}").into()))
            .group("research-message")
            .relative()
            .v_flex()
            .gap_1()
            .rounded_md()
            .p_3()
            .bg(if is_user {
                theme.selection
            } else {
                theme.muted
            })
            .when(is_user, |bubble| {
                bubble.ml_3().shadow(vec![BoxShadow {
                    color: theme.foreground.opacity(0.12),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(4.),
                    spread_radius: px(0.),
                    inset: true,
                }])
            })
            .when(!is_user, |bubble| bubble.mr_3())
            .when(show_icon, |bubble| {
                let icon = if is_user {
                    tabler!("user")
                } else {
                    tabler!("robot")
                };
                let role = tr(cx, if is_user { "You" } else { "Research" });
                bubble.child(
                    div()
                        .id("research-speaker")
                        .self_start()
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(role).build(window, cx)
                        })
                        .child(icon.small().text_color(theme.muted_foreground)),
                )
            });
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
        } else {
            let waiting = self.busy && index + 1 == self.messages.len() && message.text.is_empty();
            let trace = message.thinking.trim();
            if waiting || !trace.is_empty() {
                bubble = bubble.child(
                    div()
                        .v_flex()
                        .gap_1()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(Label::new(tr(
                            cx,
                            if waiting {
                                "Thinking…"
                            } else {
                                "Thinking trace"
                            },
                        )))
                        .when(self.expanded_thinking && !trace.is_empty(), |trace_view| {
                            trace_view.child(
                                div()
                                    .rounded_md()
                                    .bg(theme.info.opacity(0.12))
                                    .p_2()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .child(trace.to_owned()),
                            )
                        }),
                );
            }
            if !message.text.is_empty() {
                bubble = bubble.child(preview::view(
                    &message.text,
                    self.state.clone(),
                    self.platform.clone(),
                    cx,
                ));
            }
        }
        for attachment in &message.attachments {
            let unavailable =
                message.unavailable || attachment.text.is_none() && attachment.png.is_none();
            let label = if unavailable {
                format!("{} ({})", attachment.name, tr(cx, "unavailable"))
            } else if let Some(bytes) = &attachment.png {
                format!("{} ({} KiB)", attachment.name, bytes.len() / 1024)
            } else {
                format!("{} ({} KiB)", attachment.name, attachment.size_hint() / 1024)
            };
            bubble = bubble.child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(Icon::new(IconName::Paperclip).size(px(13.)))
                    .child(label),
            );
        }
        for call in &message.calls {
            bubble = bubble.child(
                Label::new(format!("{} {}", tr(cx, "Tool call:"), call.name)).text_sm(),
            );
        }
        for result in &message.results {
            let text = crate::research_chat::summarize_tool_text(&result.text);
            bubble = bubble.child(
                Label::new(format!(
                    "{} {}{}",
                    if result.is_error {
                        tr(cx, "Tool failed:")
                    } else {
                        tr(cx, "Tool result:")
                    },
                    result.name,
                    if text.is_empty() { String::new() } else { format!(" — {text}") },
                ))
                .text_sm(),
            );
        }
        if message.marker || message.compacted {
            bubble = bubble.child(
                Label::new(if message.marker {
                    tr(cx, "Earlier context was summarized; the full transcript stays visible.")
                } else {
                    tr(cx, "Included in the earlier summary but kept visible here.")
                })
                .text_xs()
                .text_color(theme.muted_foreground),
            );
        }
        if message.partial {
            bubble = bubble.child(
                Label::new(tr(cx, "Partial output — not a completed answer."))
                    .text_xs()
                    .text_color(theme.info),
            );
        }
        if let Some(id) = message.id.clone().filter(|_| !self.busy && matches!(message.role, "user" | "assistant")) {
            let mut actions = div().h_flex().gap_1()
                .absolute().top_1().right_1().p_1().rounded_md()
                .bg(if is_user { theme.selection } else { theme.muted })
                .invisible()
                .group_hover("research-message", |style| style.visible());
            actions = actions.child(
                Button::new(("research-fork", index))
                    .icon(tabler!("git-fork"))
                    .accessibility_label(tr(cx, "Fork from here"))
                    .ghost()
                    .compact()
                    .tooltip(tr(cx, "Fork into a new chat through this turn"))
                    .on_click(cx.listener({
                        let id = id.clone();
                        move |panel, _, window, cx| {
                            panel.fork_from_message(id.clone(), ForkAction::FromHere, window, cx);
                        }
                    })),
            );
            if message.role == "user" {
                actions = actions.child(
                    Button::new(("research-edit-resend", index))
                        .icon(tabler!("pencil"))
                        .tooltip(tr(cx, "Edit and resend"))
                        .accessibility_label(tr(cx, "Edit and resend"))
                        .ghost()
                        .compact()
                        .on_click(cx.listener({
                            let id = id.clone();
                            move |panel, _, window, cx| {
                                panel.fork_from_message(
                                    id.clone(),
                                    ForkAction::EditAndResend,
                                    window,
                                    cx,
                                );
                            }
                        })),
                );
            }
            if message.role == "assistant" {
                actions = actions.child(
                    Button::new(("research-retry", index))
                        .icon(tabler!("rotate-clockwise"))
                        .tooltip(tr(cx, "Retry response"))
                        .accessibility_label(tr(cx, "Retry response"))
                        .ghost()
                        .compact()
                        .on_click(cx.listener({
                            let id = id.clone();
                            move |panel, _, window, cx| {
                                panel.fork_from_message(id.clone(), ForkAction::Retry, window, cx);
                            }
                        })),
                );
            }
            actions = actions.child(
                Button::new(("research-rewind", index))
                    .icon(tabler!("history"))
                    .tooltip(tr(cx, "Preview the chat up to this message"))
                    .accessibility_label(tr(cx, "Rewind preview"))
                    .ghost()
                    .compact()
                    .on_click(cx.listener(move |panel, _, _, cx| {
                        panel.rewind_preview(&id, cx);
                    })),
            );
            bubble = bubble.child(actions);
        }
        bubble
    }

    fn render_activity(
        &self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let content = (self.busy && !self.activity.is_empty()).then(|| self.activity.clone());
        transient_bubble(
            "research-tool-activity",
            content,
            theme,
            window,
            cx,
            |activity| {
                let count = activity.len();
                div()
                    .v_flex()
                    .gap_1()
                    .children(activity.into_iter().enumerate().map(|(index, text)| {
                        research_info_row(text, theme, index + 1 == count, false)
                    }))
                    .into_any_element()
            },
        )
    }

    fn render_status(
        &self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let content = self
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
            .or_else(|| self.status.clone());
        transient_bubble(
            "research-status-bubble",
            content,
            theme,
            window,
            cx,
            |status| research_info_row(status, theme, true, true).into_any_element(),
        )
    }
}

fn research_info_row(text: String, theme: &Theme, latest: bool, wrap: bool) -> Div {
    div()
        .h_flex()
        .min_w_0()
        .items_center()
        .gap_2()
        .child(
            div()
                .size(px(5.))
                .flex_shrink_0()
                .rounded_full()
                .bg(if latest {
                    theme.accent
                } else {
                    theme.muted_foreground
                }),
        )
        .child(
            div()
                .min_w_0()
                .text_sm()
                .text_color(theme.muted_foreground)
                .when_else(
                    wrap,
                    |line| line.whitespace_normal(),
                    |line| line.overflow_hidden().whitespace_nowrap().text_ellipsis(),
                )
                .child(text),
        )
}

// All three frequencies complete whole cycles in 30 seconds.
const COMPOSER_GLOW_LOOP: std::time::Duration = std::time::Duration::from_secs(30);
const COMPOSER_GLOW_TURN_SECONDS: f32 = 1.5;

fn composer_glow(accent: Hsla, dark: bool, seconds: f32) -> (Hsla, Vec<BoxShadow>) {
    use gpui_kit::component::theme::Colorize as _;
    use std::f32::consts::TAU;

    let accent = Hsla {
        s: accent.s.clamp(0.65, 0.90),
        l: if dark {
            (accent.l * 0.65).clamp(0.28, 0.43)
        } else {
            (0.42 + accent.l * 0.48).clamp(0.61, 0.76)
        },
        a: 1.,
        ..accent
    };
    // The companion hues straddle the accent's complement by 30 degrees.
    let colors = [0., 5. / 12., 7. / 12.].map(|offset| Hsla {
        h: (accent.h + offset).rem_euclid(1.),
        ..accent
    });
    let pulse = |offset: f32| {
        0.78 + 0.10 * (TAU * (seconds * 1.1 + offset)).sin()
            + 0.035 * (TAU * (seconds * 3.7 - offset)).sin()
    };
    let phase = (seconds / COMPOSER_GLOW_TURN_SECONDS).fract();
    let rotation = phase * colors.len() as f32;
    let index = rotation.floor() as usize;
    let edge = colors[index]
        .mix_oklab(colors[(index + 1) % colors.len()], rotation.fract())
        .opacity(pulse(0.));
    let origin = point(px(0.), px(0.));
    let mut shadows = vec![BoxShadow {
        color: edge.opacity(0.60),
        offset: origin,
        blur_radius: px(6.),
        spread_radius: px(2.),
        inset: false,
    }];
    for (index, color) in colors.into_iter().enumerate() {
        let offset = index as f32 / 3.;
        let angle = TAU * (phase + offset);
        shadows.push(BoxShadow {
            color: color.opacity(0.536 * pulse(offset)),
            offset: point(px(angle.cos() * 9.), px(angle.sin() * 9.)),
            blur_radius: px(12.),
            spread_radius: px(1.),
            inset: true,
        });
    }
    (edge, shadows)
}

impl Render for ResearchPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_scope(window, cx);
        let theme = Theme::global(cx).clone();
        let activity = self.render_activity(&theme, window, cx);
        let status = self.render_status(&theme, window, cx);
        let transcript = div()
            .relative()
            .v_flex()
            .flex_1()
            .min_h(px(0.))
            .child(
                self.render_messages(&theme, cx)
                    .children(activity)
                    .children(status)
                    .when(!self.queued_prompts.is_empty(), |transcript| {
                        transcript.child(self.render_queued_prompts(&theme, cx))
                    }),
            )
            .child(
                Scrollbar::vertical(&self.message_scroll)
                    .mode(ScrollbarMode::Always)
                    .styles(|styles| {
                        let track = theme.background;
                        let thumb = theme.muted_foreground;
                        styles
                            .track(|style| style.width(px(10.)).bg(track).border_color(track))
                            .track_hover(|style| style.bg(track).border_color(track))
                            .track_active(|style| style.bg(track).border_color(track))
                            .thumb(|style| {
                                style.width(px(5.)).inset(px(0.)).bg(thumb.opacity(0.58))
                            })
                            .thumb_hover(|style| style.width(px(10.)).bg(thumb))
                            .thumb_active(|style| style.width(px(10.)).bg(theme.accent))
                    }),
            );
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
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_sm()
                    .text_color(theme.foreground)
                    .child(display_chat_title(cx, &self.chat_title)),
            )
            .child(
                Button::new("research-new-chat")
                    .icon(IconName::FilePlus)
                    .ghost()
                    .compact()
                    .flex_shrink_0()
                    .disabled(self.busy)
                    .tooltip(tr(cx, "New chat"))
                    .accessibility_label(tr(cx, "New chat"))
                    .on_click(cx.listener(|panel, _, window, cx| panel.create_new_chat(window, cx))),
            )
            .child({
                let panel = cx.entity().downgrade();
                let now = chrono::Local::now();
                let chats = self.chat_list.iter().filter(|chat| !chat.archived);
                let groups = chats.clone().map(|chat| {
                    (chat.id.clone(), tr(cx, history::date_group(chat.updated_at, now)))
                }).collect();
                let items = chats.map(|chat| {
                    (chat.id.clone(), display_chat_title(cx, &chat.title))
                }).collect();
                floating::searchable_grouped(
                    floating::Picker {
                        id: "research-history",
                        selected: String::new(),
                        disabled: false,
                        anchor: Anchor::BottomRight,
                        label: tr(cx, "History"),
                        search: tr(cx, "Search chats"),
                        new_item_label: None,
                        items,
                    },
                    Some(groups),
                    window,
                    cx,
                    move |id, window, cx| {
                        let _ = panel.update(cx, |panel, cx| {
                            panel.open_chat(&id, window, cx);
                        });
                    },
                )
            })
            .child(
                Button::new("research-toggle-thinking-trace")
                    .icon(tabler!("list-tree"))
                    .ghost()
                    .compact()
                    .flex_shrink_0()
                    .toggled(self.expanded_thinking)
                    .when(self.expanded_thinking, |button| button.bg(theme.selection))
                    .accessibility_label(tr(cx, "Expanded thinking trace"))
                    .tooltip(tr(
                        cx,
                        if self.expanded_thinking {
                            "Show compact thinking trace"
                        } else {
                            "Show expanded thinking trace"
                        },
                    ))
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.expanded_thinking = !panel.expanded_thinking;
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(self.provider_picker(cx));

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
        let panel = cx.entity();
        let model_row = div()
            .h_flex()
            .w_full()
            .items_center()
            .gap_1()
            .child(
                div()
                    .flex_1()
                    .min_w(rems(4.))
                    .child(model_picker(self, window, cx)),
            )
            .child(div().flex_shrink_0().child(thinking_picker(self, cx)))
            .child(
                Button::new("research-model-settings")
                    .icon(IconName::Settings)
                    .ghost()
                    .compact()
                    .disabled(self.busy)
                    .tooltip(tr(cx, "Model settings"))
                    .accessibility_label(tr(cx, "Model settings"))
                    .on_click(move |_, window, cx| model_settings(panel.clone(), window, cx)),
            )
            .child(
                Button::new("research-allow-web")
                    .icon(IconName::Globe)
                    .toggled(self.allow_web)
                    .ghost()
                    .compact()
                    .disabled(self.busy)
                    .tooltip(tr(cx, if self.allow_web {
                        "Web research on. Search terms and URLs are sent to the web."
                    } else {
                        "Enable web research"
                    }))
                    .accessibility_label(tr(cx, "Web research"))
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.allow_web = !panel.allow_web;
                        cx.notify();
                    })),
            )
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
            .relative()
            .w_full()
            .h(px(126.))
            .rounded_md()
            .border_1()
            .border_color(theme.input)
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
                    .text_size(rems(0.875))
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
            )
            .when(
                self.messages.is_empty() && self.composer.read(cx).value().is_empty(),
                |shell| {
                    shell.child(
                        div()
                            .absolute()
                            .top(px(12.))
                            .left(px(12.))
                            .right(px(12.))
                            .text_size(rems(0.875))
                            .text_color(theme.muted_foreground.opacity(0.7))
                            .whitespace_normal()
                            .child(endpoint_hint(self.provider, cx)),
                    )
                },
            );
        let composer_shell = if self.busy {
            let (accent, dark) = (theme.accent, theme.mode.is_dark());
            let active_glow = move |shell: Stateful<Div>, phase| {
                let (edge, shadows) =
                    composer_glow(accent, dark, phase * COMPOSER_GLOW_LOOP.as_secs_f32());
                shell.border_color(edge).shadow(shadows)
            };
            if cx.reduce_motion() {
                active_glow(composer_shell, 0.).into_any_element()
            } else {
                composer_shell
                    .with_animation(
                        "research-composer-accent-glow",
                        Animation::new(COMPOSER_GLOW_LOOP)
                            .repeat()
                            .with_max_fps(30.),
                        active_glow,
                    )
                    .into_any_element()
            }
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
                    .child(self.token_meter(&theme, cx))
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
                    .when(self.busy, |row| {
                        row.child(
                            Button::new("research-stop")
                                .icon(IconName::Square)
                                .ghost()
                                .compact()
                                .tooltip(tr(cx, "Stop"))
                                .accessibility_label(tr(cx, "Stop"))
                                .on_click(cx.listener(|this, _, _, cx| this.stop_run(cx))),
                        )
                    })
                    .child(
                        Button::new("research-send")
                            .icon(IconName::Send)
                            .custom(
                                ButtonCustomVariant::new(cx)
                                    .color(theme.accent)
                                    .foreground(on_accent(theme.accent))
                                    .hover(theme.accent.opacity(0.86))
                                    .active(theme.accent),
                            )
                            .bg(theme.accent)
                            .compact()
                            .disabled(
                                self.saving
                                    || self.rewind_through.is_some()
                                    || self.composer.read(cx).value().trim().is_empty(),
                            )
                            .tooltip(tr(cx, if self.busy { "Queue message" } else { "Send" }))
                            .accessibility_label(tr(
                                cx,
                                if self.busy { "Queue message" } else { "Send" },
                            ))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.submit_prompt(window, cx)),
                            ),
                    ),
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
            .child(transcript)
            .child(footer)
            .can_drop(|value, _, _| value.downcast_ref::<ExternalPaths>().is_some())
            .on_drop::<ExternalPaths>(move |paths, _, cx| {
                let dropped = paths.paths().to_vec();
                let _ = panel_for_drop.update(cx, |panel, cx| panel.attach_files(dropped, cx));
            })
    }
}
