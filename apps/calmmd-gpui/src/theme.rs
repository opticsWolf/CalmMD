//! Native palettes use the same color tokens as the Tauri app.

use gpui_kit::{
    component::theme::{Theme, ThemeMode},
    px, rgb, App, Global, Hsla,
};

const TOKENS: &str = include_str!("../../../src/styles/tokens.css");
const KEY: &str = "gpui-color-theme";
const TEXT_SCALE_KEY: &str = "gpui-text-scale";
pub const MIN_TEXT_SCALE: u32 = 80;
pub const MAX_TEXT_SCALE: u32 = 140;

pub const PALETTES: &[(&str, &str, bool)] = &[
    ("snow", "Snow", false),
    ("paper", "Paper", false),
    ("github-light", "GitHub Light", false),
    ("code-light", "Code Light", false),
    ("solarized-light", "Solarized Light", false),
    ("rose", "Ros\u{e9}", false),
    ("parchment", "Parchment", false),
    ("ink", "Ink", true),
    ("github-dark", "GitHub Dark", true),
    ("code-dark", "Code Dark", true),
    ("midnight", "Midnight", true),
    ("solarized-dark", "Solarized Dark", true),
    ("fjord", "Fjord", true),
    ("nightshade", "Nightshade", true),
    ("forest", "Forest", true),
];

struct Appearance {
    context: calmmd_core::AppContext,
    selected: &'static str,
    text_scale: u32,
}
impl Global for Appearance {}

pub fn init(cx: &mut App, context: calmmd_core::AppContext) {
    let saved = calmmd_core::kv::read(&context, KEY).ok().flatten();
    let selected = PALETTES
        .iter()
        .map(|entry| entry.0)
        .find(|id| Some(*id) == saved.as_deref())
        .unwrap_or("snow");
    let text_scale = calmmd_core::kv::read(&context, TEXT_SCALE_KEY)
        .ok()
        .flatten()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(100)
        .clamp(MIN_TEXT_SCALE, MAX_TEXT_SCALE);
    cx.set_global(Appearance {
        context,
        selected,
        text_scale,
    });
    apply(cx, selected);
}

pub fn selected(cx: &App) -> &'static str {
    cx.global::<Appearance>().selected
}

pub fn choose(cx: &mut App, id: &'static str) {
    let appearance = cx.global_mut::<Appearance>();
    appearance.selected = id;
    let _ = calmmd_core::kv::write(&appearance.context, KEY, id);
    apply(cx, id);
}

pub fn text_scale(cx: &App) -> u32 {
    cx.global::<Appearance>().text_scale
}

pub fn set_text_scale(cx: &mut App, percent: u32) {
    let percent = percent.clamp(MIN_TEXT_SCALE, MAX_TEXT_SCALE);
    if text_scale(cx) != percent {
        cx.global_mut::<Appearance>().text_scale = percent;
        Theme::update(cx, |theme| apply_text_scale(theme, percent));
        cx.refresh_windows();
    }
}

pub fn save_text_scale(cx: &App) {
    let appearance = cx.global::<Appearance>();
    let _ = calmmd_core::kv::write(
        &appearance.context,
        TEXT_SCALE_KEY,
        &appearance.text_scale.to_string(),
    );
}

fn apply_text_scale(theme: &mut Theme, percent: u32) {
    let scale = percent as f32 / 100.;
    theme.font_size = px(16. * scale);
    theme.mono_font_size = px(18. * scale);
}

pub fn toggle(cx: &mut App) {
    choose(
        cx,
        if Theme::global(cx).mode.is_dark() {
            "snow"
        } else {
            "ink"
        },
    );
}

pub fn set(cx: &mut App, dark: bool) {
    apply(cx, if dark { "ink" } else { "snow" });
}

pub fn css_color(value: &str) -> Option<Hsla> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#') {
        return (hex.len() == 6)
            .then(|| u32::from_str_radix(hex, 16).ok())
            .flatten()
            .map(|color| rgb(color).into());
    }
    let (components, alpha) = if let Some(value) = value.strip_prefix("rgba(") {
        (value.strip_suffix(')')?, true)
    } else {
        (value.strip_prefix("rgb(")?.strip_suffix(')')?, false)
    };
    let mut parts = components.split(',').map(str::trim);
    let r = parts.next()?.parse::<u8>().ok()?;
    let g = parts.next()?.parse::<u8>().ok()?;
    let b = parts.next()?.parse::<u8>().ok()?;
    let a: f32 = if alpha {
        parts.next()?.parse().ok()?
    } else {
        1.
    };
    if !(0. ..=1.).contains(&a) || parts.next().is_some() {
        return None;
    }
    Some(Hsla {
        a,
        ..rgb(u32::from_be_bytes([0, r, g, b])).into()
    })
}

fn block(selector: &str) -> &'static str {
    TOKENS
        .split_once(selector)
        .and_then(|(_, rest)| rest.split_once('}'))
        .map_or("", |(block, _)| block)
}

fn token<'a>(block: &'a str, key: &str) -> Option<&'a str> {
    block.lines().find_map(|line| {
        let (name, value) = line.trim().split_once(':')?;
        (name == key).then(|| value.trim().trim_end_matches(';'))
    })
}

pub fn swatches(id: &str, dark: bool) -> [Hsla; 2] {
    let color = palette_colors(id, dark);
    [
        color("--bg", rgb(0xffffff).into()),
        color("--accent", rgb(0x397dc5).into()),
    ]
}

fn palette_colors(id: &str, dark: bool) -> impl Fn(&str, Hsla) -> Hsla {
    let snow = block(":root {");
    let ink = block(":root[data-theme='dark'] {");
    let palette_selector = format!(
        ":root{}[data-color-theme='{id}'] {{",
        if dark { "[data-theme='dark']" } else { "" }
    );
    let palette = block(&palette_selector);
    move |key, fallback| {
        token(palette, key)
            .or_else(|| dark.then(|| token(ink, key)).flatten())
            .or_else(|| token(snow, key))
            .and_then(css_color)
            .unwrap_or(fallback)
    }
}

fn apply(cx: &mut App, id: &str) {
    let dark = PALETTES.iter().any(|entry| entry.0 == id && entry.2);
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    let color = palette_colors(id, dark);
    Theme::change(mode, None, cx);
    let percent = text_scale(cx);
    Theme::update(cx, |theme| {
        apply_text_scale(theme, percent);
        theme.radius = px(8.);
        theme.radius_lg = px(10.);
        theme.background = color("--bg", theme.background);
        theme.foreground = color("--fg", theme.foreground);
        theme.muted = color("--surface", theme.muted);
        theme.muted_foreground = color("--fg-muted", theme.muted_foreground);
        theme.border = color("--hairline-strong", theme.border);
        theme.accent = color("--accent", theme.accent);
        theme.accent_foreground = theme.foreground;
        theme.link = color("--link", theme.link);
        theme.caret = color("--caret", theme.caret);
        theme.selection = color("--selection", theme.selection);
        theme.primary = color("--primary", theme.primary);
        theme.primary_foreground = color("--on-primary", theme.primary_foreground);
        theme.primary_hover = color("--accent-strong", theme.primary);
        theme.primary_active = theme.primary_hover;
        theme.danger = color("--danger", theme.danger);
        theme.popover = color("--surface-raised", theme.background);
        theme.popover_foreground = theme.foreground;
        theme.sidebar = theme.muted;
        theme.sidebar_foreground = theme.foreground;
        theme.sidebar_border = theme.border;
        theme.button = theme.muted;
        theme.button_foreground = theme.foreground;
        // GPUI uses this token for both resting input borders and unchecked
        // indicators, including controls on raised dialog and popover surfaces.
        theme.input = theme.foreground.opacity(if dark { 0.40 } else { 0.34 });
    });
}
