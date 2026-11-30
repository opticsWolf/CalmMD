use super::*;
use gpui_kit::{
    assets::IconName,
    component::{
        input::InputEvent,
        menu::PopupMenuItem,
    },
};
use regex::{Regex, RegexBuilder};
use std::borrow::Cow;
use std::{ops::Range, path::PathBuf, sync::atomic::AtomicBool, time::Duration};

const LIMIT: usize = 500;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Document,
    Folders,
    Database,
}

impl Scope {
    fn label(self) -> &'static str {
        match self {
            Self::Document => "Current Document",
            Self::Folders => "Open Folders",
            Self::Database => "Database",
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Options {
    case_sensitive: bool,
    whole_words: bool,
    regex: bool,
}

#[derive(Clone)]
struct Hit {
    key: String,
    name: String,
    line: usize,
    range: Range<usize>,
    matched: String,
    snippet: String,
}

#[derive(Default)]
struct Results {
    hits: Vec<Hit>,
    limited: bool,
}

pub(super) struct SearchBar {
    owner: WeakEntity<AppView>,
    state: Entity<WorkspaceState>,
    input: Entity<InputState>,
    open: bool,
    scope: Scope,
    options: Options,
    results: Results,
    index: Option<usize>,
    status: Option<String>,
    snapshot: Option<(String, String)>,
    folders: Vec<String>,
    cancel: Arc<AtomicBool>,
    _query_events: Subscription,
    _state_changes: Subscription,
}

impl SearchBar {
    pub fn new(
        owner: WeakEntity<AppView>,
        state: Entity<WorkspaceState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr(cx, "Find text")));
        let handle = window.window_handle();
        let query_events =
            cx.subscribe(&input, move |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    this.refresh(cx);
                    if this.scope == Scope::Document && !this.results.hits.is_empty() {
                        let panel = cx.entity().downgrade();
                        let cancel = this.cancel.clone();
                        after_window_action(cx, handle, move |window, cx| {
                            if !cancel.load(Ordering::Relaxed) {
                                if let Some(panel) = panel.upgrade() {
                                    panel.update(cx, |bar, cx| bar.jump(0, window, cx));
                                }
                            }
                        });
                    }
                }
                InputEvent::PressEnter { shift, .. } => {
                    let panel = cx.entity().downgrade();
                    let previous = *shift;
                    after_window_action(cx, handle, move |window, cx| {
                        if let Some(panel) = panel.upgrade() {
                            panel.update(cx, |panel, cx| panel.step(previous, window, cx));
                        }
                    });
                }
                _ => {}
            });
        let state_changes = cx.observe(&state, |this, state, cx| {
            if !this.open {
                return;
            }
            let state = state.read(cx);
            let changed = match this.scope {
                Scope::Document => {
                    this.snapshot
                        .as_ref()
                        .map(|(key, text)| (key.as_str(), text.as_str()))
                        != state
                            .active_tab_key()
                            .as_deref()
                            .map(|key| (key, state.text()))
                }
                Scope::Folders => this.folders.as_slice() != state.folders(),
                Scope::Database => false,
            };
            if changed {
                this.refresh(cx);
            }
        });
        Self {
            owner,
            state,
            input,
            open: false,
            scope: Scope::Document,
            options: Options::default(),
            results: Results::default(),
            index: None,
            status: None,
            snapshot: None,
            folders: Vec::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            _query_events: query_events,
            _state_changes: state_changes,
        }
    }

    pub fn is_visible(&self, cx: &App) -> bool {
        self.open
            && !(self.scope == Scope::Document && self.state.read(cx).active_viewer().is_some())
    }

    pub fn toggle(&mut self, scope: Option<Scope>, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_visible(cx) {
            self.close(window, cx);
        } else {
            let scope = scope.unwrap_or(self.scope);
            let scope = if scope == Scope::Document && self.state.read(cx).active_viewer().is_some()
            {
                Scope::Folders
            } else {
                scope
            };
            self.open(Some(scope), window, cx);
        }
    }

    pub fn open(&mut self, scope: Option<Scope>, window: &mut Window, cx: &mut Context<Self>) {
        self.open = true;
        if let Some(scope) = scope {
            self.scope = scope;
        }
        self.refresh(cx);
        self.focus(window, cx);
    }

    pub fn localize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let label = tr(cx, "Find text");
        self.input
            .update(cx, |input, cx| input.set_placeholder(label, window, cx));
        cx.notify();
    }

    fn focus(&self, window: &mut Window, cx: &mut App) {
        self.input.read(cx).focus_handle(cx).focus(window, cx);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = false;
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(owner) = self.owner.upgrade() {
            let view = owner.read(cx);
            let document = view.document_view.clone();
            let editor = view.editor.read(cx).editor.input.clone();
            let mode = view.view_mode;
            document.update(cx, |document, cx| document.clear_find(cx));
            if matches!(mode, ViewMode::Source | ViewMode::Split) {
                editor.read(cx).focus_handle(cx).focus(window, cx);
            }
        }
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.index = None;
        self.results = Results::default();
        self.status = None;
        if let Some(owner) = self.owner.upgrade() {
            let document = owner.read(cx).document_view.clone();
            document.update(cx, |document, cx| document.clear_find(cx));
        }
        let state = self.state.read(cx);
        self.snapshot = state
            .active_tab_key()
            .map(|key| (key, state.text().to_owned()));
        self.folders = state.folders().to_vec();
        let services = state.services().clone();
        let query = self.input.read(cx).value().to_string();
        cx.notify();
        if query.is_empty() {
            return;
        }
        let options = self.options;
        let pattern = if options.regex {
            query
        } else {
            regex::escape(&query)
        };
        let matcher = match RegexBuilder::new(&pattern)
            .multi_line(true)
            .case_insensitive(!options.case_sensitive)
            .build()
        {
            Ok(matcher) => matcher,
            Err(error) => {
                self.status = Some(error.to_string());
                return;
            }
        };
        if self.scope == Scope::Document {
            if let Some((key, text)) = &self.snapshot {
                find_in(
                    &mut self.results,
                    &matcher,
                    options.whole_words,
                    key,
                    "",
                    text,
                    &self.cancel,
                );
            } else {
                self.status = Some(tr(cx, "No document open").to_owned());
            }
            return;
        }
        if self.scope == Scope::Folders && self.folders.is_empty() {
            self.status = Some(tr(cx, "No folders open").to_owned());
            return;
        }
        let snapshot = self.snapshot.clone();
        let folders = self.folders.clone();
        let scope = self.scope;
        let cancel = self.cancel.clone();
        self.status = Some(tr(cx, "Searching...").to_owned());
        let executor = cx.background_executor().clone();
        cx.spawn(async move |panel, cx| {
            executor.timer(Duration::from_millis(220)).await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let work_cancel = cancel.clone();
            let results = executor
                .spawn(async move {
                    search(
                        scope,
                        &services,
                        folders,
                        snapshot,
                        &matcher,
                        options.whole_words,
                        &work_cancel,
                    )
                })
                .await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let _ = panel.update(cx, |panel, cx| {
                match results {
                    Ok(results) => {
                        panel.results = results;
                        panel.status = None;
                    }
                    Err(error) => panel.status = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn step(&mut self, previous: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.results.hits.len();
        if count == 0 {
            return;
        }
        let index = match (self.index, previous) {
            (Some(index), false) => (index + 1) % count,
            (Some(index), true) => (index + count - 1) % count,
            (None, false) => 0,
            (None, true) => count - 1,
        };
        self.jump(index, window, cx);
    }

    fn jump(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.results.hits.get(index).cloned() else {
            return;
        };
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        if !is_active(self.state.read(cx), &hit.key) {
            self.state
                .update(cx, |state, cx| state.open_document(&hit.key, cx));
        }
        let state = self.state.read(cx);
        if !is_active(state, &hit.key) {
            self.status = Some(tr(cx, "Could not open this result.").to_owned());
            cx.notify();
            return;
        }
        if state.text().get(hit.range.clone()) != Some(hit.matched.as_str()) {
            self.status = Some(tr(cx, "This result changed. Run the search again.").to_owned());
            cx.notify();
            return;
        }
        self.index = Some(index);
        self.status = None;
        let view = owner.read(cx);
        let Some(path) = state.active().map(str::to_owned) else {
            return;
        };
        if matches!(view.view_mode, ViewMode::Live | ViewMode::Preview) {
            let document = view.document_view.clone();
            document.update(cx, |document, cx| document.reveal_find(path, hit.range, cx));
        } else {
            let editor = view.editor.clone();
            let text = state.text().to_owned();
            let column = text[..hit.range.start]
                .rsplit('\n')
                .next()
                .unwrap_or("")
                .encode_utf16()
                .count();
            editor.update(cx, |panel, cx| {
                panel.editor.sync_text(Some(&path), &text, window, cx);
                panel.editor.input.update(cx, |input, cx| {
                    input.set_cursor_position(
                        gpui_kit::component::input::Position::new(hit.line as u32, column as u32),
                        window,
                        cx,
                    );
                    input.set_selected_range(hit.range, cx);
                });
            });
        }
        self.focus(window, cx);
        cx.notify();
    }
}

impl Drop for SearchBar {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Render for SearchBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div().id("find-bar").v_flex().w_full().flex_shrink_0();
        if !self.is_visible(cx) {
            return panel;
        }
        let entity = cx.entity().downgrade();
        let scope = self.scope;
        let scopes = Button::new("search-scope")
            .label(tr(cx, scope.label()))
            .icon(IconName::ChevronDown)
            .compact()
            .floating_dropdown_aligned(Anchor::BottomLeft, move |mut menu, _, cx| {
                for choice in [Scope::Document, Scope::Folders, Scope::Database] {
                    let entity = entity.clone();
                    menu = menu.item(
                        PopupMenuItem::new(tr(cx, choice.label()))
                            .checked(choice == scope)
                            .disabled(
                                choice == Scope::Database && !cfg!(feature = "okfgraph-library"),
                            )
                            .on_click(move |_, window, cx| {
                                if let Some(entity) = entity.upgrade() {
                                    entity.update(cx, |bar, cx| bar.open(Some(choice), window, cx));
                                }
                            }),
                    );
                }
                menu.scrollable(false)
            });
        let entity = cx.entity().downgrade();
        let options = self.options;
        let modes = Button::new("search-options")
            .label(tr(cx, "Options"))
            .icon(IconName::ChevronDown)
            .compact()
            .floating_dropdown_aligned(Anchor::BottomLeft, move |mut menu, _, cx| {
                for (label, enabled, toggle) in [
                    ("Match Case", options.case_sensitive, 0),
                    ("Whole Words", options.whole_words, 1),
                    ("Regular Expression", options.regex, 2),
                ] {
                    let entity = entity.clone();
                    menu = menu.item(PopupMenuItem::new(tr(cx, label)).checked(enabled).on_click(
                        move |_, window, cx| {
                            if let Some(entity) = entity.upgrade() {
                                entity.update(cx, |bar, cx| {
                                    match toggle {
                                        0 => bar.options.case_sensitive ^= true,
                                        1 => bar.options.whole_words ^= true,
                                        _ => bar.options.regex ^= true,
                                    }
                                    bar.open(None, window, cx);
                                });
                            }
                        },
                    ));
                }
                menu.scrollable(false)
            });
        let theme = Theme::global(cx);
        let status = self.status.clone().unwrap_or_else(|| {
            if self.input.read(cx).value().is_empty() {
                return String::new();
            }
            let total = self.results.hits.len();
            let suffix = if self.results.limited { "+" } else { "" };
            match self.index {
                Some(index) => format!("{} / {total}{suffix}", index + 1),
                None => format!("{total}{suffix} {}", tr(cx, "matches")),
            }
        });
        panel = panel
            .key_context("FindBar")
            .on_action(cx.listener(|bar, _: &CloseSearch, window, cx| bar.close(window, cx)))
            .bg(theme.muted)
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .child(div().flex_1().min_w(px(65.)).child(Input::new(&self.input)))
                    .child(scopes)
                    .child(modes)
                    .child(
                        Button::new("find-previous")
                            .icon(IconName::ChevronUp)
                            .ghost()
                            .compact()
                            .tooltip(tr(cx, "Previous Match"))
                            .accessibility_label(tr(cx, "Previous Match"))
                            .on_click(cx.listener(|bar, _, window, cx| bar.step(true, window, cx))),
                    )
                    .child(
                        Button::new("find-next")
                            .icon(IconName::ChevronDown)
                            .ghost()
                            .compact()
                            .tooltip(tr(cx, "Next Match"))
                            .accessibility_label(tr(cx, "Next Match"))
                            .on_click(
                                cx.listener(|bar, _, window, cx| bar.step(false, window, cx)),
                            ),
                    )
                    .child(
                        Button::new("find-close")
                            .icon(IconName::X)
                            .ghost()
                            .compact()
                            .tooltip(tr(cx, "Close"))
                            .accessibility_label(tr(cx, "Close"))
                            .on_click(cx.listener(|bar, _, window, cx| bar.close(window, cx))),
                    ),
            )
            .child(div().px_2().pb_1().text_xs().child(status));
        if scope != Scope::Document && !self.results.hits.is_empty() {
            panel = panel.child(
                div()
                    .id("find-results")
                    .v_flex()
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .px_2()
                    .children(self.results.hits.iter().enumerate().map(|(index, hit)| {
                        let label = format!("{}:{}  {}", hit.name, hit.line + 1, hit.snippet);
                        Button::new(("find-hit", index))
                            .ghost()
                            .compact()
                            .w_full()
                            .toggled(Some(index) == self.index)
                            .tooltip(label.clone())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(label),
                            )
                            .on_click(
                                cx.listener(move |bar, _, window, cx| bar.jump(index, window, cx)),
                            )
                    })),
            );
        }
        panel
    }
}

fn search(
    scope: Scope,
    _services: &Services,
    folders: Vec<String>,
    active: Option<(String, String)>,
    regex: &Regex,
    whole: bool,
    cancel: &AtomicBool,
) -> Result<Results, String> {
    let mut results = Results::default();
    let mut seen = HashSet::new();
    match scope {
        Scope::Folders => {
            for root in folders {
                calmmd_core::search::visit_documents(Path::new(&root), |file, disk_text| {
                    if cancel.load(Ordering::Relaxed) || results.limited {
                        return false;
                    }
                    let key = file.to_string_lossy().into_owned();
                    let canonical = file.canonicalize().unwrap_or_else(|_| PathBuf::from(file));
                    if seen.insert(canonical) {
                        let name = file.strip_prefix(&root).unwrap_or(file).to_string_lossy();
                        find_in(
                            &mut results,
                            regex,
                            whole,
                            &key,
                            &name,
                            &working_text(&active, &key, disk_text),
                            cancel,
                        );
                    }
                    !results.limited
                });
                if cancel.load(Ordering::Relaxed) || results.limited {
                    break;
                }
            }
        }
        #[cfg(feature = "okfgraph-library")]
        Scope::Database => {
            let library = _services.library()?;
            for head in library.notes()? {
                if cancel.load(Ordering::Relaxed) || results.limited {
                    break;
                }
                let note = library.note(&head.id)?;
                let key =
                    calmmd_core::core::document_ref::DocumentRef::library(library.id(), &head.id)
                        .key();
                find_in(
                    &mut results,
                    regex,
                    whole,
                    &key,
                    &head.virtual_path,
                    &working_text(&active, &key, &note.markdown),
                    cancel,
                );
            }
        }
        #[cfg(not(feature = "okfgraph-library"))]
        Scope::Database => return Err("Database search requires the library feature.".into()),
        Scope::Document => {}
    }
    Ok(results)
}

fn same_document(a: &str, b: &str) -> bool {
    a == b
        || (!a.starts_with("calmmd-library://")
            && !b.starts_with("calmmd-library://")
            && calmmd_core::core::paths::path_key(a) == calmmd_core::core::paths::path_key(b))
}

fn is_active(state: &WorkspaceState, key: &str) -> bool {
    state
        .active_tab_key()
        .is_some_and(|active| same_document(&active, key))
}

fn working_text<'a>(
    active: &'a Option<(String, String)>,
    key: &str,
    saved: &'a str,
) -> Cow<'a, str> {
    if let Some((_, text)) = active.as_ref().filter(|(path, _)| same_document(path, key)) {
        return Cow::Borrowed(text);
    }
    // Match workspace offsets for files read from disk or imported notes.
    let saved = saved.strip_prefix('\u{feff}').unwrap_or(saved);
    if saved.contains('\r') {
        Cow::Owned(calmmd_core::core::workspace::decode_from_disk(saved).text)
    } else {
        Cow::Borrowed(saved)
    }
}

fn find_in(
    results: &mut Results,
    regex: &Regex,
    whole: bool,
    key: &str,
    name: &str,
    text: &str,
    cancel: &AtomicBool,
) {
    let word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut line = 0;
    let mut start = 0;
    let mut end = text.find('\n').unwrap_or(text.len());
    for found in regex.find_iter(text) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let range = found.range();
        if whole
            && (text[..range.start].chars().next_back().is_some_and(word)
                || text[range.end..].chars().next().is_some_and(word))
        {
            continue;
        }
        if results.hits.len() == LIMIT {
            results.limited = true;
            break;
        }
        while end < range.start {
            line += 1;
            start = end + 1;
            end = text[start..]
                .find('\n')
                .map_or(text.len(), |offset| start + offset);
        }
        let mut before: Vec<_> = text[start..range.start].chars().rev().take(45).collect();
        before.reverse();
        let after: String = text[range.start..end].chars().take(95).collect();
        let snippet = before.into_iter().collect::<String>() + &after;
        results.hits.push(Hit {
            key: key.into(),
            name: name.into(),
            line,
            range,
            matched: found.as_str().into(),
            snippet: snippet.trim().to_owned(),
        });
    }
}
