//! GPUI Kit shell: root view, dock panels and command actions.

use crate::{
    editor::MarkdownEditor,
    locale::tr,
    platform::Platform,
    preview,
    services::Services,
    state::{CoreEvents, WorkspaceState},
    theme,
};
use calmmd_core::WindowRegistry;
use gpui_kit::base::Disableable as _;
use gpui_kit::{base::StyledExt, prelude::FluentBuilder};
use gpui_kit::{
    component::{
        Sizable as _, WindowExt as _,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        dock::{BasePanel, Panel, PanelEvent},
        global_state::GlobalState,
        input::{Editor, Input, InputState},
        label::Label,
        menu::{ContextMenuExt, PopupMenu},
        resizable::{h_resizable, resizable_panel},
        theme::Theme,
    },
    *,
};
use serde_json::Value;
use std::{
    collections::HashSet,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

gpui_kit::actions!(
    calmmd,
    [
        OpenFolder,
        StartupFolder,
        RecentFolders,
        ParentFolder,
        CloseFolder,
        ReopenDocument,
        Spaces,
        ToggleSidebar,
        ToggleToolbar,
        CustomizeToolbar,
        GoToLine,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        ImageLink,
        ImageFile,
        ImageLocation,
        InsertFootnote,
        InsertMermaid,
        OrderedList,
        ChooseHeading,
        HelpShortcuts,
        HelpMarkdown,
        HelpWelcome,
        CommandPalette,
        FilePalette,
        HeadingPalette,
        ToggleSpelling,
        Appearance,
        OpenFile,
        NewDocument,
        NewTab,
        SaveDocument,
        SaveAs,
        CloseDocument,
        SaveVersion,
        RevealDocument,
        ExportHtml,
        ExportDocx,
        ExportXlsx,
        ExportPptx,
        ExportPdf,
        CopyHtml,
        StartMcp,
        StopMcp,
        NewMcpToken,
        NewWindow,
        CloseWindow,
        NextWindow,
        UndoDocument,
        RedoDocument,
        KeepMine,
        LoadTheirs,
        CopyMarkdown,
        EditorCut,
        EditorCopy,
        EditorPaste,
        EditorSelectAll,
        EditorFind,
        FormatBold,
        FormatItalic,
        FormatStrike,
        FormatCode,
        HighlightText,
        FormatLink,
        FormatHeading,
        FormatList,
        FormatTask,
        FormatQuote,
        InsertCodeBlock,
        InsertMath,
        InsertTable,
        InsertRule,
        ShowFiles,
        ShowOutline,
        ShowSearch,
        CloseSearch,
        ShowHistory,
        ToggleLineNumbers,
        ViewSource,
        ViewLive,
        ViewSplit,
        ViewPreview,
        ToggleResearch,
        ToggleResearchHistory,
        ChooseLanguage,
        InterfaceLanguage,
        About,
        ToggleTheme,
        Quit
    ]
);

mod marker;
mod office;
mod search_bar;
mod document_view;
#[cfg(feature = "okfgraph-library")]
mod database;
macro_rules! tabler {
    ($icon:literal) => {
        gpui_kit::component::Icon::default()
            .data(include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/tabler/", $icon, ".svg")))
    };
}

mod file_icons;
mod floating;
use floating::FloatingDropdown;
mod files;
#[cfg(feature = "okfgraph-library")]
mod library;
mod menu_bar;
mod mermaid;
mod parity;
#[cfg(feature = "research-agent")]
mod research;
mod startup_folder;
mod table;
mod titlebar;
mod toolbar;
pub(crate) mod viewer;
mod visual_edit;

fn navigation_highlight(row: Stateful<Div>, selected: bool, accent: Hsla) -> Stateful<Div> {
    let hover = accent.opacity(if selected { 0.24 } else { 0.12 });
    row.rounded(px(8.))
        .when(selected, |row| row.bg(accent.opacity(0.18)))
        .hover(move |style| style.bg(hover))
}

fn navigation_action_variant(cx: &App) -> ButtonCustomVariant {
    let accent = Theme::global(cx).accent;
    ButtonCustomVariant::new(cx)
        .hover(accent.opacity(0.14))
        .active(accent.opacity(0.22))
}

fn search_toggle_button(button: Button, active: bool, cx: &App) -> Button {
    let theme = Theme::global(cx);
    button.custom(navigation_action_variant(cx))
        .toggled(active)
        .when(active, |button| {
            button.primary().bg(theme.accent).text_color(on_accent(theme.accent))
        })
}

fn on_accent(color: Hsla) -> Hsla {
    if color.l < 0.55 { gpui_kit::rgb(0xffffff).into() } else { gpui_kit::rgb(0x151515).into() }
}

const LINE_NUMBERS_KEY: &str = "gpui/line-numbers";

struct LineNumbers(bool);
impl Global for LineNumbers {}

fn line_numbers(cx: &App) -> bool {
    cx.try_global::<LineNumbers>()
        .is_some_and(|preference| preference.0)
}

fn install_app_menus(cx: &mut App) {
    let menus = localized_menus(cx).into_iter().map(Menu::owned).collect();
    GlobalState::global_mut(cx).set_app_menus(menus);
    cx.set_menus(localized_menus(cx));
}

fn localized_menus(cx: &App) -> Vec<Menu> {
    fn translate(menu: &mut Menu, cx: &App) {
        menu.name = tr(cx, menu.name.as_ref()).to_owned().into();
        for item in &mut menu.items {
            match item {
                MenuItem::Submenu(menu) => translate(menu, cx),
                MenuItem::Action {
                    name,
                    action,
                    checked,
                    ..
                } => {
                    *name = tr(cx, name.as_ref()).to_owned().into();
                    if action.as_any().is::<ToggleLineNumbers>() {
                        *checked = line_numbers(cx);
                    }
                }
                _ => {}
            }
        }
    }

    let mut menus = app_menus();
    for menu in &mut menus {
        translate(menu, cx);
    }
    menus
}

fn refresh_menus(windows: &WindowList, cx: &mut App) {
    install_app_menus(cx);
    #[cfg(not(target_os = "macos"))]
    {
        let views: Vec<_> = windows
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.view.clone())
            .collect();
        let menus: Vec<_> = localized_menus(cx).into_iter().map(Menu::owned).collect();
        for view in views {
            let menu = view.read(cx).menu.clone();
            let menus = menus.clone();
            menu.update(cx, |menu, cx| menu.reload(menus, cx));
        }
    }
}

fn app_menus() -> Vec<Menu> {
    vec![
        Menu::new("File").items([
            MenuItem::action("New Window", NewWindow),
            MenuItem::action("New Document", NewDocument),
            MenuItem::action("Open…", OpenFile),
            MenuItem::action("Open Folder…", OpenFolder),
            MenuItem::action("Open Recent Folder", RecentFolders),
            MenuItem::action("Open Parent Folder", ParentFolder),
            MenuItem::action("Startup Folder", StartupFolder),
            #[cfg(feature = "okfgraph-library")]
            MenuItem::action("Database settings", library::OpenLibrary),
            MenuItem::action("Spaces", Spaces),
            MenuItem::separator(),
            MenuItem::action("Save", SaveDocument),
            MenuItem::action("Save a Copy…", SaveAs),
            MenuItem::action("Save Version...", SaveVersion),
            MenuItem::action("Version History", ShowHistory),
            MenuItem::action("Close Document", CloseDocument),
            MenuItem::action("Reopen Closed Document", ReopenDocument),
            MenuItem::action("Close Folder", CloseFolder),
            MenuItem::separator(),
            export_menu(),
            MenuItem::separator(),
            MenuItem::action("Start MCP Server", StartMcp),
            MenuItem::action("Stop MCP Server", StopMcp),
            MenuItem::action("New MCP Token", NewMcpToken),
            MenuItem::separator(),
            MenuItem::action("Reveal in File Manager", RevealDocument),
            MenuItem::separator(),
            MenuItem::action("Quit", Quit),
        ]),
        Menu::new("Edit").items([
            MenuItem::action("Undo", UndoDocument),
            MenuItem::action("Redo", RedoDocument),
            MenuItem::separator(),
            MenuItem::action("Cut", EditorCut),
            MenuItem::action("Copy", EditorCopy),
            MenuItem::action("Paste", EditorPaste),
            MenuItem::action("Select All", EditorSelectAll),
            MenuItem::separator(),
            MenuItem::action("Find in Document", EditorFind),
            MenuItem::action("Go to Line...", GoToLine),
            MenuItem::action("Search in Folder", ShowSearch),
            MenuItem::separator(),
            MenuItem::action("Copy Markdown", CopyMarkdown),
            MenuItem::action("Copy HTML", CopyHtml),
        ]),
        Menu::new("View").items([
            MenuItem::action("Source", ViewSource),
            MenuItem::action("Line Numbers", ToggleLineNumbers),
            MenuItem::action("Live", ViewLive),
            MenuItem::action("Split", ViewSplit),
            MenuItem::action("Preview", ViewPreview),
            #[cfg(feature = "research-agent")]
            MenuItem::action("Research", ToggleResearch),
            MenuItem::separator(),
            MenuItem::action("Files", ShowFiles),
            MenuItem::action("Outline", ShowOutline),
            MenuItem::action("Search", ShowSearch),
            MenuItem::action("History", ShowHistory),
            MenuItem::separator(),
            MenuItem::action("Appearance...", Appearance),
            MenuItem::action("Toggle Sidebar", ToggleSidebar),
            MenuItem::action("Toggle Toolbar", ToggleToolbar),
            MenuItem::action("Customize Toolbar...", CustomizeToolbar),
            MenuItem::action("Zoom In", ZoomIn),
            MenuItem::action("Zoom Out", ZoomOut),
            MenuItem::action("Reset Zoom", ZoomReset),
            MenuItem::separator(),
            MenuItem::action("Next Window", NextWindow),
            MenuItem::action("Close Window", CloseWindow),
        ]),
        Menu::new("Insert").items([
            MenuItem::action("Link...", FormatLink),
            MenuItem::action("Table...", InsertTable),
            MenuItem::action("Code Block", InsertCodeBlock),
            MenuItem::action("Math Block", InsertMath),
            MenuItem::action("Image File...", ImageFile),
            MenuItem::action("Image Link...", ImageLink),
            MenuItem::action("Image Asset Location...", ImageLocation),
            MenuItem::action("Mermaid Diagram", InsertMermaid),
            MenuItem::action("Footnote...", InsertFootnote),
            MenuItem::action("Horizontal Rule", InsertRule),
        ]),
        Menu::new("Format").items([
            MenuItem::action("Bold", FormatBold),
            MenuItem::action("Italic", FormatItalic),
            MenuItem::action("Strikethrough", FormatStrike),
            MenuItem::action("Inline Code", FormatCode),
            MenuItem::action("Highlight", HighlightText),
            MenuItem::separator(),
            MenuItem::action("Heading", FormatHeading),
            MenuItem::action("Heading Level...", ChooseHeading),
            MenuItem::action("Bullet List", FormatList),
            MenuItem::action("Ordered List", OrderedList),
            MenuItem::action("Task List", FormatTask),
            MenuItem::action("Quote", FormatQuote),
            table::TableEdit::menu(),
        ]),
        Menu::new("Tools").items([
            MenuItem::action("Spelling Language...", ChooseLanguage),
            MenuItem::action("Interface Language...", InterfaceLanguage),
            MenuItem::action("Command Palette...", CommandPalette),
            MenuItem::action("Go to File...", FilePalette),
            MenuItem::action("Go to Heading...", HeadingPalette),
            MenuItem::action("Check Spelling", ToggleSpelling),
            export_menu(),
        ]),
        Menu::new("Help").items([
            MenuItem::action("Keyboard Shortcuts", HelpShortcuts),
            MenuItem::action("Welcome", HelpWelcome),
            MenuItem::action("Markdown Guide", HelpMarkdown),
            MenuItem::action("About CalmMD", About),
        ]),
    ]
}

fn export_menu() -> MenuItem {
    MenuItem::submenu(Menu::new("Export").items([
        MenuItem::action("PDF...", ExportPdf),
        MenuItem::action("HTML...", ExportHtml),
        MenuItem::action("Word (.docx)…", ExportDocx),
        MenuItem::action("Excel (.xlsx)…", ExportXlsx),
        MenuItem::action("PowerPoint (.pptx)…", ExportPptx),
        MenuItem::action("Copy HTML", CopyHtml),
    ]))
}

#[derive(Clone, PartialEq, Action)]
#[action(namespace = calmmd, no_json)]
struct OpenInNewTab(String);

struct WindowEntry {
    handle: AnyWindowHandle,
    view: Entity<AppView>,
    label: String,
}

#[derive(Clone)]
struct WindowList(Arc<Mutex<Vec<WindowEntry>>>, Arc<AtomicUsize>);

#[allow(dead_code)]
/// Registers actions/key bindings and opens the first shell window.
pub fn init(
    cx: &mut App,
    services: Arc<Services>,
    events: Entity<CoreEvents>,
    platform: Arc<dyn Platform>,
    prompt: Option<crate::startup::Prompt>,
) {
    let show_numbers = calmmd_core::kv::read(&services.context, LINE_NUMBERS_KEY)
        .ok()
        .flatten()
        .as_deref()
        == Some("true");
    cx.set_global(LineNumbers(show_numbers));
    let locale = calmmd_core::kv::read(&services.context, crate::locale::KEY)
        .ok()
        .flatten();
    gpui_kit::component::set_locale(if locale.as_deref() == Some("de") {
        "de"
    } else {
        "en"
    });
    let windows = WindowList(
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(AtomicUsize::new(0)),
    );
    register_actions(
        cx,
        services.clone(),
        events.clone(),
        platform.clone(),
        windows.clone(),
    );
    let (handle, view) = open_shell_window(cx, services, events, platform, windows);
    if let Some(prompt) = prompt {
        match prompt {
            #[cfg(feature = "okfgraph-library")]
            crate::startup::Prompt::Library => {
                after_window_action(cx, handle, move |window, cx| {
                    library::open_default(&view, window, cx);
                });
            }
            prompt => after_window_action(cx, handle, move |window, cx| {
                if view.read(cx).state.read(cx).root().is_none() {
                    startup_folder::show(&view, Some(prompt), window, cx);
                }
            }),
        }
    }
}

fn register_actions(
    cx: &mut App,
    services: Arc<Services>,
    events: Entity<CoreEvents>,
    platform: Arc<dyn Platform>,
    windows: WindowList,
) {
    install_app_menus(cx);
    parity::register(cx, &windows);
    table::register(cx, &windows);
    files::register(cx, &windows);
    mermaid::register(cx, &windows);
    startup_folder::register(cx, &windows);
    #[cfg(feature = "okfgraph-library")]
    library::register(cx, &windows);
    #[cfg(feature = "research-agent")]
    {
        let research_windows = windows.clone();
        cx.on_action(move |_: &ToggleResearch, cx| {
            let Some(entry) = active_entry(&research_windows, cx) else {
                return;
            };
            let _ = entry.view.update(cx, |view, cx| {
                view.research_open = !view.research_open;
                cx.notify();
            });
        });
        let research_windows = windows.clone();
        cx.on_action(move |_: &ToggleResearchHistory, cx| {
            let Some(entry) = active_entry(&research_windows, cx) else {
                return;
            };
            let _ = entry.view.update(cx, |view, cx| {
                view.research_history_open = !view.research_history_open;
                if view.research_history_open {
                    view.research.update(cx, |panel, cx| panel.refresh_chat_list(cx));
                }
                cx.notify();
            });
        });
    }

    cx.bind_keys([
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-o", OpenFolder, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-o", OpenFolder, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-n", NewDocument, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-n", NewDocument, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-s", SaveDocument, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-s", SaveDocument, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-w", CloseDocument, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-w", CloseDocument, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-f", ShowSearch, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-f", ShowSearch, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-f", EditorFind, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-f", EditorFind, Some("Input")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-f", EditorFind, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-f", EditorFind, Some("Input")),
        KeyBinding::new("escape", CloseSearch, Some("FindBar")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-b", FormatBold, Some("Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-b", FormatBold, Some("Input")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-i", FormatItalic, Some("Input")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-i", FormatItalic, Some("Input")),
    ]);

    let closed_windows = windows.clone();
    let closed_services = services.clone();
    cx.on_window_closed(move |cx, id| {
        let entry = {
            let mut entries = closed_windows.0.lock().unwrap();
            entries
                .iter()
                .position(|entry| entry.handle.window_id() == id)
                .map(|index| entries.remove(index))
        };
        if let Some(entry) = entry {
            let state = entry.view.read(cx).state.clone();
            let _ = state.update(cx, |state, cx| state.flush_before_close(cx));
            closed_services.windows.remove(&entry.label);
            closed_services.claims.release(&entry.label);
            closed_services.autosave.dispose_clean_owner(&entry.label);
            let _ = closed_services.workspace.remove_window(&entry.label);
        }
    })
    .detach();
    let number_windows = windows.clone();
    cx.on_action(move |_: &ToggleLineNumbers, cx| {
        let Some(entry) = active_entry(&number_windows, cx) else {
            return;
        };
        let state = entry.view.read(cx).state.clone();
        let show = !line_numbers(cx);
        if let Err(error) = calmmd_core::kv::write(
            state.read(cx).context(),
            LINE_NUMBERS_KEY,
            if show { "true" } else { "false" },
        ) {
            state.update(cx, |state, cx| state.set_message(error, cx));
            return;
        }
        cx.set_global(LineNumbers(show));
        refresh_menus(&number_windows, cx);
        let views: Vec<_> = number_windows
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.view.clone())
            .collect();
        for view in views {
            let view = view.read(cx);
            let editor = view.editor.clone();
            let status = view.status.clone();
            editor.update(cx, |_, cx| cx.notify());
            status.update(cx, |_, cx| cx.notify());
        }
    });

    let action_open_windows = windows.clone();
    cx.on_action(move |_: &OpenFolder, cx| {
        let Some(entry) = active_entry(&action_open_windows, cx) else {
            return;
        };
        let view = entry.view.read(cx);
        let platform = view.platform.clone();
        let state = view.state.clone();
        after_window_action(cx, entry.handle, move |window, cx| {
            let selected =
                platform.open_folder(window, state.read(cx).active_root().map(Path::new));
            cx.spawn(async move |cx| {
                let Some(path) = selected.await else { return };
                if let Err(error) = state.update(cx, |state, cx| state.add_folder(path, cx)) {
                    let _ = state.update(cx, |state, cx| state.set_message(error.clone(), cx));
                    rfd::AsyncMessageDialog::new()
                        .set_title(crate::locale::translate("Could not open folder"))
                        .set_description(crate::locale::translate(&error))
                        .set_level(rfd::MessageLevel::Error)
                        .show()
                        .await;
                }
            })
            .detach();
        });
    });

    let file_windows = windows.clone();
    let file_platform = platform.clone();
    cx.on_action(move |_: &OpenFile, cx| {
        if let Some(entry) = active_entry(&file_windows, cx) {
            let state = entry.view.read(cx).state.clone();
            let platform = file_platform.clone();
            cx.spawn(async move |cx| {
                let Some(path) = platform.open_file() else {
                    return;
                };
                let _ = state.update(cx, |state, cx| {
                    state.open_dropped_paths(
                        vec![Value::String(path.to_string_lossy().into_owned())],
                        cx,
                    )
                });
            })
            .detach();
        }
    });

    let close_tabs = windows.clone();
    cx.on_action(move |_: &CloseDocument, cx| {
        if let Some(entry) = active_entry(&close_tabs, cx) {
            let state = entry.view.read(cx).state.clone();
            if let Some(path) = state.read(cx).active_tab_key() {
                state.update(cx, |state, cx| state.close_tab(&path, cx));
            }
        }
    });

    office::register::<ExportDocx>(&windows, "docx", cx);
    office::register::<ExportXlsx>(&windows, "xlsx", cx);
    office::register::<ExportPptx>(&windows, "pptx", cx);
    let html_windows = windows.clone();
    cx.on_action(move |_: &ExportHtml, cx| {
        let Some(entry) = active_entry(&html_windows, cx) else {
            return;
        };
        after_window_action(cx, entry.handle, move |window, cx| {
            parity::export_options(entry.view, window, cx, false, None)
        });
    });
    let pdf_windows = windows.clone();
    cx.on_action(move |_: &ExportPdf, cx| {
        let Some(entry) = active_entry(&pdf_windows, cx) else {
            return;
        };
        after_window_action(cx, entry.handle, move |window, cx| {
            parity::export_options(entry.view, window, cx, true, None)
        });
    });

    let mcp_start_windows = windows.clone();
    let mcp_start_services = services.clone();
    cx.on_action(move |_: &StartMcp, cx| {
        let Some(entry) = active_entry(&mcp_start_windows, cx) else {
            return;
        };
        let state = entry.view.read(cx).state.clone();
        let manager = mcp_start_services.mcp.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        mcp_runtime().spawn(async move {
            let _ = tx.send(manager.start().await);
        });
        cx.spawn(async move |cx| {
            let result = rx
                .await
                .unwrap_or_else(|_| Err("MCP server task stopped".into()));
            let _ = cx.update(|cx| match result {
                Ok(status) => {
                    if let (Some(url), Some(token)) = (status.url, status.token) {
                        cx.write_to_clipboard(ClipboardItem::new_string(format!(
                            "{url} · token: {token}"
                        )));
                    }
                    state.update(cx, |state, cx| {
                        state.set_message("MCP connection copied".into(), cx)
                    });
                }
                Err(error) => state.update(cx, |state, cx| {
                    state.set_message(format!("Could not start MCP: {error}"), cx)
                }),
            });
        })
        .detach();
    });
    let mcp_stop_windows = windows.clone();
    let mcp_stop_services = services.clone();
    cx.on_action(move |_: &StopMcp, cx| {
        let Some(entry) = active_entry(&mcp_stop_windows, cx) else {
            return;
        };
        let state = entry.view.read(cx).state.clone();
        let manager = mcp_stop_services.mcp.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        mcp_runtime().spawn(async move {
            manager.stop().await;
            let _ = tx.send(());
        });
        cx.spawn(async move |cx| {
            let _ = rx.await;
            let _ = state.update(cx, |state, cx| {
                state.set_message("MCP server stopped".into(), cx)
            });
        })
        .detach();
    });

    let mcp_token_windows = windows.clone();
    let mcp_token_services = services.clone();
    cx.on_action(move |_: &NewMcpToken, cx| {
        let Some(entry) = active_entry(&mcp_token_windows, cx) else {
            return;
        };
        let state = entry.view.read(cx).state.clone();
        let manager = mcp_token_services.mcp.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        mcp_runtime().spawn(async move {
            let _ = tx.send(manager.new_token().await);
        });
        cx.spawn(async move |cx| {
            let result = rx
                .await
                .unwrap_or_else(|_| Err("MCP server task stopped".into()));
            let _ = cx.update(|cx| match result {
                Ok(status) if status.enabled => {
                    if let (Some(url), Some(token)) = (status.url, status.token) {
                        cx.write_to_clipboard(ClipboardItem::new_string(format!(
                            "{url} · token: {token}"
                        )));
                    }
                    state.update(cx, |state, cx| {
                        state.set_message("New MCP token copied".into(), cx)
                    });
                }
                Ok(_) => state.update(cx, |state, cx| {
                    state.set_message("Start the MCP server before rotating its token".into(), cx)
                }),
                Err(error) => state.update(cx, |state, cx| {
                    state.set_message(format!("Could not rotate the MCP token: {error}"), cx)
                }),
            });
        })
        .detach();
    });

    let copy_html_windows = windows.clone();
    cx.on_action(move |_: &CopyHtml, cx| {
        let Some(entry) = active_entry(&copy_html_windows, cx) else {
            return;
        };
        let state = entry.view.read(cx).state.clone();
        let Some(path) = state.read(cx).active().map(str::to_owned) else {
            state.update(cx, |state, cx| {
                state.set_message("Open a document before exporting".into(), cx)
            });
            return;
        };
        let text = state.read(cx).text().to_owned();
        cx.spawn(async move |cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let prefs = calmmd_core::core::export::prefs::resolve_prefs(None);
                    calmmd_core::core::export::body::build_html(
                        &text,
                        &path,
                        &prefs,
                        &Value::Null,
                        false,
                    )
                })
                .await;
            let _ = cx.update(|cx| match result {
                Ok(html) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(html));
                    state.update(cx, |state, cx| state.set_message("HTML copied".into(), cx));
                }
                Err(error) => state.update(cx, |state, cx| {
                    state.set_message(format!("Export failed: {error}"), cx)
                }),
            });
        })
        .detach();
    });

    let save_as_windows = windows.clone();
    let save_as_platform = platform.clone();
    cx.on_action(move |_: &SaveAs, cx| {
        let Some(entry) = active_entry(&save_as_windows, cx) else {
            return;
        };
        let state = entry.view.read(cx).state.clone();
        let Some(name) = state.read(cx).active().map(|path| {
            Path::new(path)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        }) else {
            state.update(cx, |state, cx| {
                state.set_message("No document is open".into(), cx)
            });
            return;
        };
        let platform = save_as_platform.clone();
        cx.spawn(async move |cx| {
            let Some(path) = platform.save_file(&name) else {
                return;
            };
            let _ = state.update(cx, |state, cx| state.save_as(path, cx));
        })
        .detach();
    });

    let save_windows = windows.clone();
    cx.on_action(move |_: &SaveDocument, cx| {
        if let Some(entry) = active_entry(&save_windows, cx) {
            let _ = entry.view.update(cx, |view, cx| {
                view.state.update(cx, |state, cx| state.save_active(cx));
            });
        }
    });

    let version_windows = windows.clone();
    cx.on_action(move |_: &SaveVersion, cx| {
        let Some(entry) = active_entry(&version_windows, cx) else {
            return;
        };
        let state = entry.view.read(cx).state.clone();
        if state
            .read(cx)
            .active_ref()
            .and_then(calmmd_core::core::document_ref::DocumentRef::file_path)
            .is_none()
        {
            state.update(cx, |state, cx| {
                state.set_message(
                    "Library revision history is not wired into Save Version yet.".into(),
                    cx,
                )
            });
            return;
        }
        let Some(path) = state.read(cx).active().map(str::to_owned) else {
            return;
        };
        after_window_action(cx, entry.handle, move |window, cx| {
            crate::menu_dialogs::text_prompt(
                window,
                cx,
                "Save Version",
                "Version name (optional)",
                "",
                move |name, _, cx| {
                    let document = state.read(cx);
                    if document.active() != Some(path.as_str()) {
                        return Err("The active document changed.".into());
                    }
                    document.services().history.save(
                        &path,
                        document.text(),
                        (!name.is_empty()).then_some(name),
                    )?;
                    state.update(cx, |state, cx| {
                        state.set_message("Version saved".into(), cx)
                    });
                    Ok(())
                },
            );
        });
    });
    let reveal_windows = windows.clone();
    let reveal_platform = platform.clone();
    cx.on_action(move |_: &RevealDocument, cx| {
        if let Some(entry) = active_entry(&reveal_windows, cx) {
            let state = entry.view.read(cx).state.clone();
            let document = state.read(cx).active_ref().cloned();
            let result = match document {
                Some(calmmd_core::core::document_ref::DocumentRef::File { path }) => {
                    reveal_platform.reveal(Path::new(&path))
                }
                Some(calmmd_core::core::document_ref::DocumentRef::Library { .. }) => {
                    Err("Library notes do not have a direct file path yet.".into())
                }
                None => Err("No document is open".into()),
            };
            if let Err(error) = result {
                state.update(cx, |state, cx| state.set_message(error, cx));
            }
        }
    });

    let tab_windows = windows.clone();
    cx.on_action(move |action: &OpenInNewTab, cx| {
        if let Some(entry) = active_entry(&tab_windows, cx) {
            entry
                .view
                .read(cx)
                .state
                .clone()
                .update(cx, |state, cx| state.open_in_new_tab(&action.0, cx));
        }
    });

    let new_doc_windows = windows.clone();
    cx.on_action(move |_: &NewDocument, cx| {
        if let Some(entry) = active_entry(&new_doc_windows, cx) {
            let _ = entry.view.update(cx, |view, cx| {
                view.state.update(cx, |state, cx| state.create_untitled(cx));
            });
        }
    });

    let new_services = services.clone();
    let new_events = events.clone();
    let new_platform = platform.clone();
    let new_windows = windows.clone();
    cx.on_action(move |_: &NewWindow, cx| {
        open_shell_window(
            cx,
            new_services.clone(),
            new_events.clone(),
            new_platform.clone(),
            new_windows.clone(),
        );
    });

    let cycle_windows = windows.clone();
    cx.on_action(move |_: &NextWindow, cx| {
        let handles: Vec<AnyWindowHandle> = cycle_windows
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.handle)
            .collect();
        if handles.is_empty() {
            return;
        }
        let active = cx.active_window().map(|handle| handle.window_id());
        let next = handles
            .iter()
            .find(|handle| Some(handle.window_id()) == active)
            .and_then(|current| {
                handles
                    .iter()
                    .cycle()
                    .skip_while(|handle| handle.window_id() != current.window_id())
                    .nth(1)
                    .copied()
            })
            .unwrap_or(handles[0]);
        after_window_action(cx, next, |window, _| window.activate_window());
    });

    let close_windows = windows.clone();
    cx.on_action(move |_: &CloseWindow, cx| {
        if let Some(entry) = active_entry(&close_windows, cx) {
            let can_close = entry.view.update(cx, |view, cx| {
                view.state
                    .update(cx, |state, cx| state.flush_before_close(cx))
            });
            if can_close {
                after_window_action(cx, entry.handle, |window, _| window.remove_window());
            }
        }
    });
    macro_rules! editor_action {
        ($action:ty, $native:expr) => {{
            let windows = windows.clone();
            cx.on_action(move |_: &$action, cx| {
                if let Some(entry) = active_entry(&windows, cx) {
                    after_window_action(cx, entry.handle, move |window, cx| {
                        dispatch_editor_action(&entry.view, Box::new($native), window, cx);
                    });
                }
            });
        }};
    }
    editor_action!(UndoDocument, gpui_kit::component::input::Undo);
    editor_action!(RedoDocument, gpui_kit::component::input::Redo);
    editor_action!(EditorCut, gpui_kit::component::input::Cut);
    editor_action!(EditorCopy, gpui_kit::component::input::Copy);
    editor_action!(EditorPaste, gpui_kit::component::input::Paste);
    editor_action!(EditorSelectAll, gpui_kit::component::input::SelectAll);

    macro_rules! format_action {
        ($action:ty, $before:literal, $after:literal) => {{
            let windows = windows.clone();
            cx.on_action(move |_: &$action, cx| {
                if let Some(entry) = active_entry(&windows, cx) {
                    let view = entry.view.clone();
                    after_window_action(cx, entry.handle, move |window, cx| {
                        let Some(input) = input_for_edit(&view, window, cx) else {
                            return;
                        };
                        input.update(cx, |editor, cx| {
                            let selected = editor.selected_value();
                            editor.replace(
                                format!("{}{}{}", $before, selected, $after),
                                window,
                                cx,
                            );
                        });
                        sync_edit(&view, &input, window, cx);
                        finish_format_action(&view, &input, window, cx);
                    });
                }
            });
        }};
    }
    register_inline_toggle::<FormatBold>(cx, &windows, "**");
    register_inline_toggle::<FormatItalic>(cx, &windows, "*");
    register_inline_toggle::<FormatStrike>(cx, &windows, "~~");
    register_inline_toggle::<FormatCode>(cx, &windows, "`");
    let highlight_windows = windows.clone();
    cx.on_action(move |_: &HighlightText, cx| {
        if let Some(entry) = active_entry(&highlight_windows, cx) {
            after_window_action(cx, entry.handle, move |window, cx| {
                marker::palette(entry.view, window, cx);
            });
        }
    });
    register_insert_dialog::<FormatLink>(
        cx,
        &windows,
        "Insert Link",
        "Link destination",
        "",
        |url, selected| {
            if url.is_empty() || url.chars().any(char::is_control) {
                return Err("Enter a link destination.".into());
            }
            let destination = url.replace('<', "%3C").replace('>', "%3E");
            let label = if selected.is_empty() {
                "Link"
            } else {
                selected
            };
            Ok(format!("[{label}](<{destination}>)"))
        },
    );
    register_insert_dialog::<InsertTable>(
        cx,
        &windows,
        "Insert Table",
        "Columns x rows",
        "2 x 2",
        markdown_table,
    );
    register_line_format::<FormatHeading>(cx, &windows, "## ");
    register_line_format::<FormatList>(cx, &windows, "- ");
    register_line_format::<OrderedList>(cx, &windows, "1. ");
    register_line_format::<FormatTask>(cx, &windows, "- [ ] ");
    register_line_format::<FormatQuote>(cx, &windows, "> ");
    format_action!(InsertCodeBlock, "```\n", "\n```");
    format_action!(
        InsertMermaid,
        "\n\x60\x60\x60mermaid\nflowchart TD\n    A --> B\n\x60\x60\x60\n",
        ""
    );
    format_action!(InsertMath, "$$\n", "\n$$");
    format_action!(InsertRule, "\n---\n", "");

    macro_rules! sidebar_action {
        ($action:ty, $tab:expr) => {{
            let windows = windows.clone();
            cx.on_action(move |_: &$action, cx| {
                if let Some(entry) = active_entry(&windows, cx) {
                    let sidebar = entry.view.update(cx, |view, cx| {
                        view.sidebar_open = true;
                        cx.notify();
                        view.sidebar.clone()
                    });
                    sidebar.update(cx, |sidebar, cx| {
                        sidebar.tab = $tab;
                        cx.notify();
                    });

                }
            });
        }};
    }
    sidebar_action!(ShowFiles, SidebarTab::Files);
    sidebar_action!(ShowOutline, SidebarTab::Outline);
    let document_search_windows = windows.clone();
    cx.on_action(move |_: &EditorFind, cx| {
        if let Some(entry) = active_entry(&document_search_windows, cx) {
            let view = entry.view.read(cx);
            if let Some(path) = view.state.read(cx).active_viewer() {
                if let Some(viewer) = view.viewers.get(path).cloned() {
                    viewer.update(cx, |viewer, cx| viewer.find(cx));
                }
                return;
            }
        }
        open_search(&document_search_windows, search_bar::Scope::Document, cx);
    });
    let folder_search_windows = windows.clone();
    cx.on_action(move |_: &ShowSearch, cx| {
        open_search(&folder_search_windows, search_bar::Scope::Folders, cx);
    });
    sidebar_action!(ShowHistory, SidebarTab::History);

    macro_rules! view_action {
        ($action:ty, $mode:expr) => {{
            let windows = windows.clone();
            cx.on_action(move |_: &$action, cx| {
                if let Some(entry) = active_entry(&windows, cx) {
                    entry.view.update(cx, |view, cx| view.set_mode($mode, cx));
                }
            });
        }};
    }
    view_action!(ViewSource, ViewMode::Source);
    view_action!(ViewLive, ViewMode::Live);
    view_action!(ViewSplit, ViewMode::Split);
    view_action!(ViewPreview, ViewMode::Preview);
    cx.bind_keys([KeyBinding::new(
        "escape",
        document_view::FinishBlock,
        Some("DocumentBlock"),
    )]);
    #[cfg(target_os = "macos")]
    let modes = ["cmd-1", "cmd-2", "cmd-3", "cmd-4"];
    #[cfg(not(target_os = "macos"))]
    let modes = ["ctrl-1", "ctrl-2", "ctrl-3", "ctrl-4"];
    cx.bind_keys([
        KeyBinding::new(modes[0], ViewSource, None),
        KeyBinding::new(modes[1], ViewLive, None),
        KeyBinding::new(modes[2], ViewSplit, None),
        KeyBinding::new(modes[3], ViewPreview, None),
    ]);

    let language_windows = windows.clone();
    cx.on_action(move |_: &ChooseLanguage, cx| {
        let Some(entry) = active_entry(&language_windows, cx) else {
            return;
        };
        let status = entry.view.read(cx).status.clone();
        status.update(cx, |status, cx| status.open_menu(StatusMenu::Spelling, cx));
    });
    cx.on_action(|_: &About, cx| {
        rfd::MessageDialog::new()
            .set_title(tr(cx, "About CalmMD"))
            .set_description(tr(
                cx,
                "CalmMD — a local Markdown editor\n\nYour documents stay on your computer.",
            ))
            .set_buttons(rfd::MessageButtons::Ok)
            .show();
    });
    let keep_windows = windows.clone();
    cx.on_action(move |_: &KeepMine, cx| {
        if let Some(entry) = active_entry(&keep_windows, cx) {
            let _ = entry.view.update(cx, |view, cx| {
                view.state
                    .update(cx, |state, cx| state.resolve_conflict(true, cx));
            });
        }
    });
    let theirs_windows = windows.clone();
    cx.on_action(move |_: &LoadTheirs, cx| {
        if let Some(entry) = active_entry(&theirs_windows, cx) {
            let _ = entry.view.update(cx, |view, cx| {
                view.state
                    .update(cx, |state, cx| state.resolve_conflict(false, cx));
            });
        }
    });
    let copy_windows = windows.clone();
    let copy_platform = platform.clone();
    cx.on_action(move |_: &CopyMarkdown, cx| {
        if let Some(entry) = active_entry(&copy_windows, cx) {
            let text = entry.view.read(cx).state.read(cx).text().to_owned();
            copy_platform.copy(&text, cx);
        }
    });
    cx.on_action(|_: &ToggleTheme, cx| theme::toggle(cx));
    let appearance_windows = windows.clone();
    cx.on_action(move |_: &Appearance, cx| {
        if let Some(entry) = active_entry(&appearance_windows, cx) {
            let status = entry.view.read(cx).status.clone();
            status.update(cx, |status, cx| status.open_menu(StatusMenu::Appearance, cx));
        }
    });
    let interface_windows = windows.clone();
    let interface_context = services.context.clone();
    cx.on_action(move |_: &InterfaceLanguage, cx| {
        if let Some(entry) = active_entry(&interface_windows, cx) {
            let state = entry.view.read(cx).state.clone();
            let windows = interface_windows.clone();
            let context = interface_context.clone();
            after_window_action(cx, entry.handle, move |window, cx| {
                interface_language_dialog(context, windows, state, window, cx)
            });
        }
    });
    cx.bind_keys([
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-z", UndoDocument, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-y", RedoDocument, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-z", RedoDocument, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-z", UndoDocument, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-z", RedoDocument, None),
        KeyBinding::new("ctrl-alt-z", UndoDocument, None),
        KeyBinding::new("ctrl-alt-shift-z", RedoDocument, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new(
            "ctrl-shift-z",
            gpui_kit::component::input::Redo,
            Some("Input"),
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-alt-t", ToggleTheme, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-alt-t", ToggleTheme, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-c", CopyMarkdown, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-c", CopyMarkdown, None),
    ]);
    let quit_windows = windows.clone();
    cx.on_action(move |_: &Quit, cx| {
        let views: Vec<_> = quit_windows
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.view.clone())
            .collect();
        if views.into_iter().all(|view| {
            view.update(cx, |view, cx| {
                view.state
                    .update(cx, |state, cx| state.flush_before_close(cx))
            })
        }) {
            cx.quit();
        }
    });

    // Also flush when the OS initiates application shutdown rather than the menu action.
    let quit_services = services.clone();
    cx.on_app_quit(move |_| {
        for window in quit_services.windows.windows() {
            if let Err(error) = quit_services.autosave.flush_owner(&window.label) {
                eprintln!("Could not save before quitting: {error}");
            }
        }
        async {}
    })
    .detach();
}

fn open_shell_window(
    cx: &mut App,
    services: Arc<Services>,
    events: Entity<CoreEvents>,
    platform: Arc<dyn Platform>,
    windows: WindowList,
) -> (AnyWindowHandle, Entity<AppView>) {
    // The core registry starts with "main", so count actual shell windows here. The first window
    // must use "main" too, or the restored session and MCP's default target are not visible.
    let label = window_label(windows.1.fetch_add(1, Ordering::Relaxed));
    services.windows.register(&label);

    let (handle, view) = gpui_kit::open_window(titlebar::window_options(), cx, |window, cx| {
        cx.new(|cx| {
            AppView::new(
                window,
                cx,
                services.clone(),
                events.clone(),
                platform.clone(),
                label.clone(),
            )
        })
    })
    .expect("failed to open CalmMD window");
    windows.0.lock().unwrap().push(WindowEntry {
        handle,
        view: view.clone(),
        label,
    });
    (handle, view)
}

fn open_search(windows: &WindowList, scope: search_bar::Scope, cx: &mut App) {
    if let Some(entry) = active_entry(windows, cx) {
        let bar = entry.view.read(cx).search_bar.clone();
        after_window_action(cx, entry.handle, move |window, cx| {
            bar.update(cx, |bar, cx| bar.open(Some(scope), window, cx));
        });
    }
}

/// Root view of one GPUI window.
pub struct AppView {
    state: Entity<WorkspaceState>,
    #[cfg(not(target_os = "macos"))]
    menu: Entity<menu_bar::MenuBar>,
    sidebar: Entity<SidebarPanel>,
    editor: Entity<EditorPanel>,
    preview: Entity<PreviewPanel>,
    document_view: Entity<document_view::DocumentView>,
    viewers: std::collections::HashMap<String, Entity<viewer::Viewer>>,
    visible_viewer: Option<String>,
    search_bar: Entity<search_bar::SearchBar>,
    status: Entity<StatusPanel>,
    #[cfg(feature = "research-agent")]
    research: Entity<research::ResearchPanel>,
    view_mode: ViewMode,
    sidebar_open: bool,
    #[cfg(feature = "research-agent")]
    research_open: bool,
    #[cfg(feature = "research-agent")]
    research_history_open: bool,
    toolbar_visible: bool,
    toolbar_items: Vec<String>,
    images_in_root: bool,
    zoom: f32,
    last_title: String,
    platform: Arc<dyn Platform>,
    #[allow(dead_code)]
    window_label: String,
    #[allow(dead_code)]
    services: Arc<Services>,
    #[allow(dead_code)]
    events: Entity<CoreEvents>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Source,
    Live,
    Split,
    Preview,
}

impl AppView {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        services: Arc<Services>,
        events: Entity<CoreEvents>,
        platform: Arc<dyn Platform>,
        window_label: String,
    ) -> Self {
        let state = cx.new(|cx| {
            WorkspaceState::new(services.clone(), events.clone(), window_label.clone(), cx)
        });
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        let close_state = state.clone();
        window.on_window_should_close(cx, move |_, cx| {
            close_state.update(cx, |state, cx| state.flush_before_close(cx))
        });
        #[cfg(not(target_os = "macos"))]
        let menus: Vec<_> = localized_menus(cx).into_iter().map(Menu::owned).collect();
        #[cfg(not(target_os = "macos"))]
        let menu = menu_bar::MenuBar::new(menus, state.clone(), cx);
        let sidebar = cx.new(|cx| {
            cx.observe(&state, |_, _, cx| cx.notify()).detach();
            SidebarPanel::new(state.clone(), cx)
        });
        let editor = cx.new(|cx| {
            cx.observe(&state, |_, _, cx| cx.notify()).detach();
            EditorPanel::new(state.clone(), window, cx)
        });
        let preview = cx.new(|cx| {
            cx.observe(&state, |_, _, cx| cx.notify()).detach();
            PreviewPanel::new(state.clone(), platform.clone(), cx)
        });
        let document_view = cx.new(|cx| {
            cx.observe(&state, |_, _, cx| cx.notify()).detach();
            document_view::DocumentView::new(state.clone(), editor.clone(), platform.clone())
        });
        let owner = cx.entity().downgrade();
        let search_bar = cx.new(|cx| search_bar::SearchBar::new(owner, state.clone(), window, cx));
        cx.observe(&search_bar, {
            let last_visible = std::cell::Cell::new(false);
            move |_, bar, cx| {
                let visible = bar.read(cx).is_visible(cx);
                if last_visible.replace(visible) != visible {
                    cx.notify();
                }
            }
        }).detach();
        let source_input = editor.read(cx).editor.input.clone();
        cx.observe(&source_input, |_, _, cx| cx.notify()).detach();
        cx.observe(&document_view, |_, _, cx| cx.notify()).detach();
        let status = cx.new(|cx| {
            cx.observe(&state, |_, _, cx| cx.notify()).detach();
            StatusPanel::new(state.clone(), cx)
        });
        #[cfg(feature = "research-agent")]
        let research = cx.new(|cx| {
            cx.observe(&state, |_, _, cx| cx.notify()).detach();
            research::ResearchPanel::new(
                state.clone(),
                services.clone(),
                platform.clone(),
                window,
                cx,
            )
        });
        #[cfg(feature = "research-agent")]
        cx.observe(&research, |view, _, cx| {
            if view.research_history_open {
                cx.notify();
            }
        }).detach();

        let toolbar_items = toolbar::load(state.read(cx));
        let images_in_root = calmmd_core::kv::read(state.read(cx).context(), "gpui/image-location")
            .ok()
            .flatten()
            .as_deref()
            == Some("root");
        Self {
            state,
            #[cfg(not(target_os = "macos"))]
            menu,
            sidebar,
            editor,
            preview,
            document_view,
            viewers: Default::default(),
            visible_viewer: None,
            search_bar,
            status,
            #[cfg(feature = "research-agent")]
            research,
            view_mode: ViewMode::Live,
            sidebar_open: true,
            #[cfg(feature = "research-agent")]
            research_open: false,
            #[cfg(feature = "research-agent")]
            research_history_open: false,
            toolbar_visible: true,
            toolbar_items,
            images_in_root,
            zoom: 1.0,
            last_title: String::new(),
            platform,
            window_label,
            services,
            events,
        }
    }

    fn render_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let workspace = self.state.read(cx);
        let active = workspace.active_viewer().map(str::to_owned);
        self.viewers.retain(|path, view| {
            if self.state.read(cx).tabs().contains(path) {
                return true;
            }
            view.update(cx, |view, cx| view.release(window, cx));
            false
        });
        if self.visible_viewer != active {
            if let Some(previous) = self.visible_viewer.as_ref().and_then(|path| self.viewers.get(path)) {
                previous.update(cx, |view, cx| view.detach_textures(window, cx));
            }
            self.visible_viewer = active.clone();
        }
        let path = active?;
        let format = viewer::Format::of(&path)?;
        let viewer = self.viewers.entry(path.clone()).or_insert_with(|| {
            cx.new(|cx| viewer::Viewer::new(path.into(), format, self.platform.clone(), cx))
        });
        Some(div().size_full().child(viewer.clone()).into_any_element())
    }

    fn set_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.view_mode != mode {
            self.view_mode = mode;
            self.document_view
                .update(cx, |document, cx| document.set_mode(mode, cx));
            cx.notify();
        }
    }

    fn mode_switch(&self, selection: Hsla, cx: &mut Context<Self>) -> impl IntoElement {
        let mut controls = div().h_flex().gap_1();
        use gpui_kit::assets::IconName;
        for (id, label, icon, mode) in [
            ("source", "Source", IconName::Code, ViewMode::Source),
            ("live", "Live", IconName::FilePen, ViewMode::Live),
            ("split", "Split", IconName::Columns2, ViewMode::Split),
            ("preview", "Preview", IconName::Eye, ViewMode::Preview),
        ] {
            controls = controls.child(
                Button::new(id)
                    .icon(icon)
                    .tooltip(tr(cx, label))
                    .accessibility_label(tr(cx, label))
                    .toggled(self.view_mode == mode)
                    .ghost()
                    .compact()
                    .when(self.view_mode == mode, |button| button.bg(selection))
                    .on_click(cx.listener(move |view, _, _, cx| view.set_mode(mode, cx))),
            );
        }
        controls
    }
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.clone();
        let theme = Theme::global(cx);
        let (background, border, accent, selection) = (
            theme.background,
            theme.border,
            theme.accent,
            theme.selection,
        );
        let title = match self.state.read(cx).active_tab_key() {
            Some(_) => format!("{} — CalmMD", self.state.read(cx).title()),
            None => "CalmMD".to_owned(),
        };
        if self.last_title != title {
            window.set_window_title(&title);
            self.last_title = title;
        }
        let root = div()
            .id("workspace-root")
            .v_flex()
            .size_full()
            .child(titlebar::render(self, window, cx));
        #[cfg(not(target_os = "macos"))]
        let root = root.when(!titlebar::can_fit_menus(window), |root| {
            root.child(
                div()
                    .h(rems(1.75))
                    .flex_shrink_0()
                    .bg(background)
                    .child(self.menu.clone()),
            )
        });
        let mut tabs = div()
            .id("document-tabs")
            .h_flex()
            .items_center()
            .gap_1()
            .h(rems(2.375))
            .flex_shrink_0()
            .border_b_1()
            .border_color(border)
            .px(px(8.))
            .overflow_x_scroll();
        let active = self.state.read(cx).active_tab_key();
        for path in self.state.read(cx).tabs() {
            let path = path.clone();
            let name = self.state.read(cx).tab_label(&path);
            let selected = active.as_deref() == Some(&path);
            let open_state = self.state.clone();
            let close_state = self.state.clone();
            let close_path = path.clone();
            tabs = tabs.child(
                navigation_highlight(
                    div().id(SharedString::from(format!("tab-row:{path}"))),
                    selected,
                    accent,
                )
                    .h_flex()
                    .items_center()
                    .flex_shrink_0()
                    .child(
                        Button::new(ElementId::Name(format!("tab:{path}").into()))
                            .label(name)
                            .custom(ButtonCustomVariant::new(cx))
                            .compact()
                            .on_click(move |_, _, cx| {
                                open_state.update(cx, |state, cx| state.open_document(&path, cx))
                            }),
                    )
                    .child(
                        Button::new(ElementId::Name(format!("close-tab:{close_path}").into()))
                            .icon(gpui_kit::assets::IconName::X)
                            .mr(px(3.))
                            .custom(navigation_action_variant(cx))
                            .small()
                            .tooltip(tr(cx, "Close Tab"))
                            .accessibility_label(tr(cx, "Close Tab"))
                            .on_click(move |_, _, cx| {
                                close_state.update(cx, |state, cx| state.close_tab(&close_path, cx))
                            }),
                    ),
            );
        }
        tabs = tabs.child(
            Button::new("add-tab")
                .label("+")
                .ghost()
                .compact()
                .tooltip(tr(cx, "New Tab"))
                .accessibility_label(tr(cx, "New Tab"))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(NewTab), cx)),
        );
        let viewer = self.render_viewer(window, cx);
        let read_only = viewer.is_some();
        let panes = viewer.unwrap_or_else(|| match self.view_mode {
            ViewMode::Split => h_resizable("document-panes")
                .child(
                    resizable_panel()
                        .size_range(px(180.)..px(4000.))
                        .child(self.editor.clone()),
                )
                .child(
                    resizable_panel()
                        .size_range(px(180.)..px(4000.))
                        .child(self.preview.clone()),
                )
                .into_any_element(),
            ViewMode::Source => div()
                .size_full()
                .child(self.editor.clone())
                .into_any_element(),
            ViewMode::Live | ViewMode::Preview => div()
                .size_full()
                .child(self.document_view.clone())
                .into_any_element(),
        });
        if !read_only && !titlebar::can_fit_modes(window) {
            tabs = tabs
                .child(div().flex_1())
                .child(self.mode_switch(selection, cx));
        }
        let diagram_tools = (!read_only).then(|| mermaid::render(self, cx)).flatten();
        let main = div()
            .v_flex()
            .size_full()
            .child(tabs)
            .when(!read_only && self.toolbar_visible, |main| {
                main.child(toolbar::render(&self.toolbar_items, border, &self.search_bar, cx))
            })
            .children(diagram_tools)
            .child(div().flex_1().min_h(px(0.)).child(panes))
            .child(self.search_bar.clone());
        let workspace_layout = if self.sidebar_open {
            h_resizable("workspace-columns")
                .child(
                    resizable_panel()
                        .size(px(248.))
                        .size_range(px(180.)..px(480.))
                        .fixed()
                        .child(self.sidebar.clone()),
                )
                .child(resizable_panel().child(main))
                .into_any_element()
        } else {
            main.into_any_element()
        };
        #[cfg(feature = "research-agent")]
        let body = if self.research_open {
            h_resizable("research-columns")
                .child(resizable_panel().child(workspace_layout))
                .child(
                    resizable_panel()
                        .size(px(380.))
                        .size_range(px(300.)..px(760.))
                        .child(self.research.clone()),
                )
                .into_any_element()
        } else {
            workspace_layout
        };
        #[cfg(not(feature = "research-agent"))]
        let body = workspace_layout;
        #[cfg(feature = "research-agent")]
        let body = if self.research_history_open {
            self.research.update(cx, |panel, cx| panel.sync_scope(window, cx));
            let view = cx.entity().downgrade();
            let history = research::history::render(&self.research, window, cx, move |chat, window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.research_open = true;
                    view.research.update(cx, |panel, cx| panel.open_chat(chat, window, cx));
                    cx.notify();
                });
            });
            h_resizable("research-history-columns")
                .child(resizable_panel().child(body))
                .child(resizable_panel().size(px(256.)).size_range(px(194.)..px(420.)).fixed().child(history))
                .into_any_element()
        } else {
            body
        };
        root.can_drop(|value, _, _| value.downcast_ref::<ExternalPaths>().is_some())
            .on_drop::<ExternalPaths>(move |paths, _, cx| {
                let values: Vec<Value> = paths
                    .paths()
                    .iter()
                    .map(|path| Value::String(path.to_string_lossy().into_owned()))
                    .collect();
                let _ = state.update(cx, |state, cx| state.open_dropped_paths(values, cx));
            })
            .child(div().flex_1().min_h(px(0.)).child(body))
            .child(
                div()
                    .h(px(28.))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(border)
                    .child(self.status.clone()),
            )
            .context_menu(|menu, _, cx| {
                menu
                    .menu_with_icon(
                        tr(cx, "New Document"),
                        file_icons::menu_action(gpui_kit::assets::IconName::FilePlus),
                        Box::new(NewDocument),
                    )
                    .menu_with_icon(
                        tr(cx, "Open Folder…"),
                        file_icons::menu_action(gpui_kit::assets::IconName::FolderOpen),
                        Box::new(OpenFolder),
                    )
                    .separator()
                    .menu_with_icon(
                        tr(cx, "Undo"),
                        file_icons::menu_action(gpui_kit::assets::IconName::Undo2),
                        Box::new(UndoDocument),
                    )
                    .menu_with_icon(
                        tr(cx, "Redo"),
                        file_icons::menu_action(gpui_kit::assets::IconName::Redo2),
                        Box::new(RedoDocument),
                    )
                    .separator()
                    .menu_with_icon(
                        tr(cx, "Appearance"),
                        file_icons::menu_action(gpui_kit::assets::IconName::Palette),
                        Box::new(Appearance),
                    )
                    .scrollable(false)
            })
    }
}

fn window_label(open_windows: usize) -> String {
    if open_windows == 0 {
        "main".to_owned()
    } else {
        format!("window-{}", open_windows + 1)
    }
}

fn active_entry(windows: &WindowList, cx: &App) -> Option<WindowEntry> {
    let active = cx.active_window()?.window_id();
    windows
        .0
        .lock()
        .unwrap()
        .iter()
        .find(|entry| entry.handle.window_id() == active)
        .map(|entry| WindowEntry {
            handle: entry.handle,
            view: entry.view.clone(),
            label: entry.label.clone(),
        })
}

struct DialogPlacement {
    origin: Point<Pixels>,
    entrance: gpui_kit::base::TransitionState<f32>,
    started: std::cell::Cell<bool>,
}

impl DialogPlacement {
    fn near(window: &Window) -> Self {
        Self {
            origin: window.mouse_position(),
            entrance: Default::default(),
            started: Default::default(),
        }
    }

    fn apply(
        &self,
        dialog: gpui_kit::component::dialog::Dialog,
        width: Pixels,
        height: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui_kit::component::dialog::Dialog {
        use gpui_kit::component::dialog::DialogEntrance;

        let viewport = window.viewport_size();
        let margin = px(16.);
        let width = width.min((viewport.width - 2. * margin).max(px(0.)));
        let (left, top, direction) = dialog_position(viewport, self.origin, width, height, margin);

        let motion = gpui_kit::base::Transition::new(std::time::Duration::from_millis(180));
        if !self.started.replace(true) {
            self.entrance.sample(0., motion.clone(), window, cx);
        }
        let progress = self.entrance.sample(1., motion, window, cx).value;
        dialog
            .w(width)
            .entrance(DialogEntrance::Fade)
            .margin_top(top)
            .relative()
            .left(left)
            .top(window.rem_size() * direction * (1. - progress))
    }
}

fn dialog_position(
    viewport: Size<Pixels>,
    origin: Point<Pixels>,
    width: Pixels,
    height: Pixels,
    margin: Pixels,
) -> (Pixels, Pixels, f32) {
    let column_width = viewport.width / 3.;
    let center = if origin.x < column_width {
        column_width / 2.
    } else if origin.x >= column_width * 2. {
        viewport.width - column_width / 2.
    } else {
        viewport.width / 2.
    };
    let max_left = (viewport.width - width - margin).max(margin);
    let left = (center - width / 2.).clamp(margin, max_left);
    let centered_left = (viewport.width - width) / 2.;
    let from_bottom = origin.y >= viewport.height / 2.;
    let top = if from_bottom {
        origin.y - height - margin
    } else {
        origin.y + margin
    };
    (left - centered_left, top.max(margin), if from_bottom { 1. } else { -1. })
}

#[cfg(test)]
mod dialog_tests {
    use super::dialog_position;
    use gpui_kit::{point, px, size};

    #[test]
    fn dialogs_follow_the_launcher_column_and_enter_from_its_side() {
        let viewport = size(px(1200.), px(800.));
        let position = |x, y| {
            dialog_position(viewport, point(px(x), px(y)), px(400.), px(300.), px(16.))
        };
        assert_eq!(position(40., 40.), (px(-384.), px(56.), -1.));
        assert_eq!(position(600., 40.), (px(0.), px(56.), -1.));
        assert_eq!(position(1160., 760.), (px(384.), px(444.), 1.));
    }
}

fn interface_language_dialog(
    context: calmmd_core::AppContext,
    windows: WindowList,
    state: Entity<WorkspaceState>,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let selected_german = &*gpui_kit::component::locale() == "de";
        let choices = div()
            .h_flex()
            .gap_2()
            .child(
                Button::new("interface-language-english")
                    .label("English")
                    .when(!selected_german, |button| button.primary())
                    .on_click({
                        let context = context.clone();
                        let windows = windows.clone();
                        let state = state.clone();
                        move |_, window, cx| {
                            set_interface_language("en", &context, &windows, &state, window, cx);
                        }
                    }),
            )
            .child(
                Button::new("interface-language-german")
                    .label("Deutsch")
                    .when(selected_german, |button| button.primary())
                    .on_click({
                        let context = context.clone();
                        let windows = windows.clone();
                        let state = state.clone();
                        move |_, window, cx| {
                            set_interface_language("de", &context, &windows, &state, window, cx);
                        }
                    }),
            );
        dialog
            .title(tr(cx, "Interface Language"))
            .child(choices)
            .footer(
                Button::new("interface-language-close")
                    .label(tr(cx, "Close"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
    });
}

fn set_interface_language(
    language: &'static str,
    context: &calmmd_core::AppContext,
    windows: &WindowList,
    state: &Entity<WorkspaceState>,
    window: &mut Window,
    cx: &mut App,
) {
    if let Err(error) = calmmd_core::kv::write(context, crate::locale::KEY, language) {
        state.update(cx, |state, cx| state.set_message(error, cx));
        window.refresh();
        return;
    }
    gpui_kit::component::set_locale(language);
    refresh_menus(windows, cx);
    cx.refresh_windows();
    window.close_dialog(cx);
}

fn export_document(view: &Entity<AppView>, note: &office::ExportNote, pdf: bool, options: Value, cover: Value, cx: &mut App) {
    let state = view.read(cx).state.clone();
    let path = note.path.clone();
    let text = note.text.clone();
    let extension = if pdf { "pdf" } else { "html" };
    let name = Path::new(&path)
        .with_extension(extension)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let platform = view.read(cx).platform.clone();
    cx.spawn(async move |cx| {
        let Some(output) = platform.save_file(&name) else {
            return;
        };
        let out = output.to_string_lossy().into_owned();
        let displayed_path = out.clone();
        let result = cx
            .background_executor()
            .spawn(async move {
                let source = Path::new(&path);
                if source == output
                    || std::fs::canonicalize(&output)
                        .ok()
                        .zip(std::fs::canonicalize(source).ok())
                        .is_some_and(|(output, source)| output == source)
                {
                    return Err(
                        "Choose an export destination different from the source document.".into(),
                    );
                }
                use calmmd_core::core::export::{body, prefs};
                let prefs = prefs::resolve_prefs(Some(&options));
                let fallback = Path::new(&path)
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy();
                let cover = prefs::resolve_cover(
                    &text,
                    &fallback,
                    (!cover.is_null()).then_some(&cover),
                    &prefs,
                );
                if pdf {
                    body::export_pdf(&path, &out, &text, &prefs, &cover)
                } else {
                    body::export_html(&path, &out, &text, &prefs, &cover)
                }
            })
            .await;
        let message = match result {
            Ok(_) => format!("Exported {displayed_path}"),
            Err(error) => format!("Export failed: {error}"),
        };
        let _ = state.update(cx, |state, cx| state.set_message(message, cx));
    })
    .detach();
}

fn input_for_edit(
    view: &Entity<AppView>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<gpui_kit::component::input::EditorState>> {
    let view = view.read(cx);
    let state = view.state.read(cx);
    let path = state.active()?.to_owned();
    let document = view.document_view.read(cx);
    if let Some(input) = document.input(cx) {
        if !document.is_visual_edit(cx) {
            return Some(input);
        }
    }
    let selection = document.visual_selection(cx);
    if document.is_visual_edit(cx) && selection.is_none() {
        return None;
    }
    let text = state.text().to_owned();
    let selection = selection
        .or_else(|| (view.view_mode == ViewMode::Preview).then_some(text.len()..text.len()));
    view.editor.clone().update(cx, |panel, cx| {
        panel.editor.sync_text(Some(&path), &text, window, cx);
        let input = panel.editor.input.clone();
        if let Some(selection) = selection {
            input.update(cx, |input, cx| input.set_selected_range(selection, cx));
        }
        Some(input)
    })
}

fn sync_edit(
    view: &Entity<AppView>,
    input: &Entity<gpui_kit::component::input::EditorState>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = view.read(cx);
    if view.document_view.read(cx).input(cx).as_ref() == Some(input) {
        view.document_view
            .clone()
            .update(cx, |view, cx| view.apply_edit(input, window, cx));
    } else if &view.editor.read(cx).editor.input == input {
        let text = input.read(cx).value().to_string();
        let document = view.document_view.clone();
        let state = view.state.clone();
        document.update(cx, |document, cx| {
            document.source_command(&text, window, cx)
        });
        state.update(cx, |state, cx| state.editor_changed(text, cx));
    }
}

fn finish_format_action(
    view: &Entity<AppView>,
    input: &Entity<gpui_kit::component::input::EditorState>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = view.read(cx);
    let visible = if matches!(view.view_mode, ViewMode::Preview | ViewMode::Live) {
        view.document_view.read(cx).input(cx)
    } else {
        Some(input.clone())
    };
    if let Some(input) = visible {
        input.read(cx).focus_handle(cx).focus(window, cx);
    }
}

fn register_inline_toggle<A: Action>(cx: &mut App, windows: &WindowList, marker: &'static str) {
    let windows = windows.clone();
    cx.on_action(move |_: &A, cx| {
        let Some(entry) = active_entry(&windows, cx) else {
            return;
        };
        let view = entry.view.clone();
        after_window_action(cx, entry.handle, move |window, cx| {
            let Some(input) = input_for_edit(&view, window, cx) else {
                return;
            };
            input.update(cx, |editor, cx| {
                let value = editor.value();
                let range = editor.selected_range();
                let selected = &value[range.clone()];
                if let Some(inner) = selected
                    .strip_prefix(marker)
                    .and_then(|part| part.strip_suffix(marker))
                {
                    editor.replace(inner, window, cx);
                } else if value[..range.start].ends_with(marker)
                    && value[range.end..].starts_with(marker)
                {
                    editor.set_selected_range(
                        range.start - marker.len()..range.end + marker.len(),
                        cx,
                    );
                    editor.replace(selected, window, cx);
                } else if !selected.is_empty() {
                    editor.replace(format!("{marker}{selected}{marker}"), window, cx);
                    editor.set_selected_range(
                        range.start + marker.len()..range.end + marker.len(),
                        cx,
                    );
                }
            });
            sync_edit(&view, &input, window, cx);
            finish_format_action(&view, &input, window, cx);
        });
    });
}

fn register_line_format<A: Action>(cx: &mut App, windows: &WindowList, prefix: &'static str) {
    let windows = windows.clone();
    cx.on_action(move |_: &A, cx| {
        let Some(entry) = active_entry(&windows, cx) else {
            return;
        };
        let view = entry.view.clone();
        after_window_action(cx, entry.handle, move |window, cx| {
            let Some(input) = input_for_edit(&view, window, cx) else {
                return;
            };
            input.update(cx, |editor, cx| {
                let source = editor.value();
                let selection = editor.selected_range();
                let start = source[..selection.start]
                    .rfind('\n')
                    .map_or(0, |offset| offset + 1);
                // A selection ending at the start of a line excludes that line.
                let end =
                    if selection.end > selection.start && source[..selection.end].ends_with('\n') {
                        selection.end - 1
                    } else {
                        source[selection.end..]
                            .find('\n')
                            .map_or(source.len(), |offset| selection.end + offset)
                    };
                let replacement = source[start..end]
                    .split('\n')
                    .map(|line| {
                        if let Some(rest) = line.strip_prefix(prefix) {
                            rest.to_owned()
                        } else {
                            format!("{prefix}{line}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                editor.set_selected_range(start..end, cx);
                editor.replace(replacement, window, cx);
            });
            sync_edit(&view, &input, window, cx);
            finish_format_action(&view, &input, window, cx);
        });
    });
}

fn register_insert_dialog<A: Action>(
    cx: &mut App,
    windows: &WindowList,
    title: &'static str,
    label: &'static str,
    initial: &'static str,
    build: fn(&str, &str) -> Result<String, String>,
) {
    let windows = windows.clone();
    cx.on_action(move |_: &A, cx| {
        let Some(entry) = active_entry(&windows, cx) else {
            return;
        };
        let view = entry.view.clone();
        let state = view.read(cx).state.clone();
        after_window_action(cx, entry.handle, move |window, cx| {
            let Some(path) = state.read(cx).active().map(str::to_owned) else {
                state.update(cx, |state, cx| {
                    state.set_message("Open a document first.".into(), cx)
                });
                return;
            };
            let Some(input) = input_for_edit(&view, window, cx) else {
                return;
            };
            let original = input.read(cx).value();
            let source = state.read(cx).text().to_owned();
            let selection = input.read(cx).selected_range();
            crate::menu_dialogs::text_prompt(
                window,
                cx,
                title,
                label,
                initial,
                move |value, window, cx| {
                    if state.read(cx).active() != Some(path.as_str())
                        || input.read(cx).value() != original
                        || state.read(cx).text() != source
                    {
                        return Err("The document changed. Reopen this dialog to try again.".into());
                    }
                    let replacement =
                        build(value, original.get(selection.clone()).unwrap_or_default())?;
                    input.update(cx, |editor, cx| {
                        editor.set_selected_range(selection.clone(), cx);
                        editor.replace(replacement, window, cx);
                    });
                    sync_edit(&view, &input, window, cx);
                    Ok(())
                },
            );
        });
    });
}

fn markdown_table(dimensions: &str, selection: &str) -> Result<String, String> {
    let (columns, rows) = dimensions
        .split_once(['x', 'X', '\u{00d7}'])
        .ok_or("Enter columns x rows, for example 3 x 2.")?;
    let parse = |value: &str| {
        value
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|size| (1..=30).contains(size))
    };
    let (Some(columns), Some(rows)) = (parse(columns), parse(rows)) else {
        return Err("Use a number from 1 to 30 for each dimension.".into());
    };
    let row = |cells: Vec<String>| format!("| {} |", cells.join(" | "));
    let mut table = vec![
        row((1..=columns).map(|i| format!("Column {i}")).collect()),
        row(vec!["---".into(); columns]),
    ];
    let mut first_cell = vec![String::new(); columns];
    first_cell[0] = selection
        .lines()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('|', r"\|");
    table.push(row(first_cell));
    table.extend((1..rows).map(|_| row(vec![String::new(); columns])));
    Ok(format!("\n\n{}\n\n", table.join("\n")))
}

/// GPUI temporarily takes the window out of the application during a click
/// or shortcut dispatch. Reopening its handle in the callback would fail.
fn after_window_action(
    cx: &mut App,
    handle: AnyWindowHandle,
    run: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    cx.defer(move |cx| {
        if let Err(error) = handle.update(cx, |_, window, cx| run(window, cx)) {
            eprintln!("Could not dispatch CalmMD window action: {error}");
        }
    });
}

fn dispatch_editor_action(
    view: &Entity<AppView>,
    action: Box<dyn Action>,
    window: &mut Window,
    cx: &mut App,
) {
    if view.read(cx).state.read(cx).active().is_none() {
        return;
    }
    let mode = view.read(cx).view_mode;
    if matches!(mode, ViewMode::Live | ViewMode::Preview) {
        if let Some(input) = view.read(cx).document_view.read(cx).input(cx) {
            let focus = input.read(cx).focus_handle(cx);
            focus.focus(window, cx);
            focus.dispatch_action(action.as_ref(), window, cx);
            return;
        }
        if mode == ViewMode::Preview {
            return;
        }
        view.update(cx, |view, cx| {
            view.set_mode(ViewMode::Source, cx);
        });
        let input = view.read(cx).editor.read(cx).editor.input.clone();
        window.on_next_frame(move |window, cx| {
            let focus = input.read(cx).focus_handle(cx);
            focus.focus(window, cx);
            window.dispatch_action(action, cx);
        });
    } else {
        let focus = view
            .read(cx)
            .editor
            .read(cx)
            .editor
            .input
            .read(cx)
            .focus_handle(cx);
        focus.focus(window, cx);
        focus.dispatch_action(action.as_ref(), window, cx);
    }
}

fn panel_focus(cx: &App) -> FocusHandle {
    cx.focus_handle()
}

fn mcp_runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("MCP runtime")
    })
}

struct SidebarPanel {
    state: Entity<WorkspaceState>,
    focus: FocusHandle,
    tab: SidebarTab,
    expanded: HashSet<String>,
    collapsed_roots: HashSet<String>,
    nav_width: Pixels,
    favourites_collapsed: bool,
    selected_source: Option<String>,
    #[cfg(feature = "okfgraph-library")]
    database: Entity<database::DatabaseTree>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Files,
    #[cfg(feature = "okfgraph-library")]
    Database,
    Outline,
    History,
}

impl SidebarPanel {
    #[cfg(feature = "okfgraph-library")]
    fn database_tree(state: &Entity<WorkspaceState>, cx: &mut Context<Self>) -> Entity<database::DatabaseTree> {
        let database = cx.new(|cx| {
            cx.observe(state, |_, _, cx| cx.notify()).detach();
            let mut tree = database::DatabaseTree::new(state.clone());
            tree.refresh(cx);
            tree
        });
        cx.observe(&database, |_, _, cx| cx.notify()).detach();
        database
    }

    fn new(state: Entity<WorkspaceState>, cx: &mut Context<Self>) -> Self {
        #[cfg(feature = "okfgraph-library")]
        let database = Self::database_tree(&state,cx);
        Self {
            state,
            focus: panel_focus(cx),
            tab: SidebarTab::Files,
            selected_source: None,
            #[cfg(feature = "okfgraph-library")]
            database,
            expanded: HashSet::new(),
            collapsed_roots: HashSet::new(),
            nav_width: px(0.),
            favourites_collapsed: false,
        }
    }
}

impl EventEmitter<PanelEvent> for SidebarPanel {}
impl Focusable for SidebarPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl BasePanel for SidebarPanel {
    fn panel_name(&self) -> &'static str {
        "Files"
    }
}

impl Panel for SidebarPanel {
    fn title(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Label::new(tr(cx, "Files"))
    }
}

impl Render for SidebarPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let theme = Theme::global(cx);
        let sidebar_bg = theme.background;
        let border = theme.border;
        let mut column = div()
            .id("sidebar-content")
            .v_flex()
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll();
        let files_header = (self.tab == SidebarTab::Files).then(|| self.files_header(cx));
        let header = div().px(px(12.0)).pt(px(10.0)).pb(px(8.0)).child(
            Button::new("spaces")
                .icon(gpui_kit::assets::IconName::FolderOpen)
                .label(state.space_name().unwrap_or_else(|| tr(cx, "No Space").into()))
                .ghost()
                .w_full()
                .on_click(|_, window, cx| window.dispatch_action(Box::new(Spaces), cx)),
        );
        let mut nav = div()
            .h_flex()
            .justify_between()
            .items_center()
            .mx(px(10.))
            .mb(px(8.))
            .gap(px(1.));
        let items = [
            (SidebarTab::Files, "side-files", "Filesystem", tabler!("folder-open")),
            #[cfg(feature = "okfgraph-library")]
            (SidebarTab::Database, "side-database", "Database", tabler!("database")),
            (SidebarTab::Outline, "side-outline", "Outline", tabler!("list-tree")),
            (SidebarTab::History, "side-history", "History", gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Clock)),
        ];
        // Reserve each icon button first, then spend the remaining width on
        // translated labels in Filesystem, Database, Outline, History order.
        let mut needed = px(items.len() as f32 * 35.);
        for (tab, id, title, icon) in items {
            let label = tr(cx, title);
            let label_width = _window.text_system().shape_line(label.into(), px(14.), &[TextRun {
                len: label.len(), font: _window.text_style().font(), color: theme.foreground, background_color: None,
                underline: None, strikethrough: None,
            }], None).width;
            needed += label_width + px(10.);
            let show_label = self.nav_width >= needed;
            nav = nav.child(
                Button::new(id)
                    .icon(icon)
                    .when(show_label, |b| b.label(label))
                    .tooltip(tr(cx, title))
                    .accessibility_label(tr(cx, title))
                    .ghost()
                    .compact()
                    .flex_shrink_0()
                    .when(self.tab == tab, |button| button.bg(theme.accent.opacity(0.16)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tab;
                        #[cfg(feature = "okfgraph-library")]
                        if tab == SidebarTab::Database {
                            this.database.update(cx, |database, cx| database.refresh(cx));
                        }
                        cx.notify();
                    })),
            );
        }

        use gpui_kit::base::ElementExt as _;
        let owner = cx.entity().downgrade();
        let measured = self.nav_width;
        let nav = nav.on_prepaint(move |bounds, window, cx| {
            let width = bounds.size.width;
            if measured != width {
                let owner = owner.clone();
                window.defer(cx, move |_,cx| {
                    if let Some(owner) = owner.upgrade() {
                        owner.update(cx, |panel,cx| { if panel.nav_width != width { panel.nav_width = width; cx.notify(); } });
                    }
                });
            }
        });

        #[cfg(feature = "okfgraph-library")]
        if self.tab == SidebarTab::Database {
            column = column.child(self.database.clone());
        }

        if self.tab == SidebarTab::Files {
            column = column.child(self.render_files(cx));
            let state = self.state.read(cx);

            if !state.recovery_drafts().is_empty() {
                column = column.child(
                    div()
                        .px(px(12.0))
                        .py(px(6.0))
                        .child(Label::new(tr(cx, "RECOVER DRAFTS"))),
                );
                for draft in state.recovery_drafts() {
                    let id = draft.id.clone();
                    let path = draft.record.path.as_deref().unwrap_or("");
                    let name = draft
                        .record
                        .document_ref
                        .as_ref()
                        .and_then(calmmd_core::core::document_ref::DocumentRef::library_ids)
                        .map(|(_, note_id)| {
                            format!(
                                "{} {}",
                                tr(cx, "Library note"),
                                &note_id[..note_id.len().min(8)]
                            )
                        })
                        .unwrap_or_else(|| {
                            path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned()
                        });
                    let state = self.state.clone();
                    column = column.child(
                        div().px(px(8.0)).child(
                            Button::new(ElementId::Name(format!("recover-draft:{id}").into()))
                                .label(crate::locale::message(cx, &format!("Recover {name}")))
                                .compact()
                                .on_click(move |_, _, cx| {
                                    state.update(cx, |state, cx| state.recover_draft(&id, cx))
                                }),
                        ),
                    );
                }
            }
        } else if self.tab == SidebarTab::Outline {
            column = column.child(Label::new(tr(cx, "Outline")).px_2().pb_2());
            if let Ok(parsed) = calmmd_core::core::markdown::parse_document(state.text()) {
                if parsed.headings.is_empty() {
                    column = column.child(div().px(px(12.)).child(
                        Label::new(tr(cx, "No headings")).text_color(theme.muted_foreground),
                    ));
                }
                for heading in parsed.headings {
                    column = column.child(
                        div()
                            .px(px(12. + 10. * (heading.level.saturating_sub(1) as f32)))
                            .child(
                                Button::new(("outline-line", heading.line))
                                    .label(heading.text)
                                    .ghost()
                                    .compact()
                                    .on_click(move |_, window, cx| {
                                        parity::jump_in_window(window, cx, heading.line)
                                    }),
                            ),
                    );
                }
            }
        } else if self.tab == SidebarTab::History {
            column = column.child(Label::new(tr(cx, "History")).px_2().pb_2());
            #[cfg(feature = "okfgraph-library")]
            if matches!(
                state.active_ref(),
                Some(calmmd_core::core::document_ref::DocumentRef::Library { .. })
            ) {
                let revisions = state.library_revisions().to_vec();
                let current_revision = state.active_library_revision();
                if revisions.is_empty() {
                    column = column.child(div().px(px(12.)).child(
                        Label::new(tr(cx, "No saved versions")).text_color(theme.muted_foreground),
                    ));
                }
                for revision in revisions {
                    let state = self.state.clone();
                    let number = revision.revision;
                    column = column.child(Button::new(ElementId::Name(format!("library-revision:{number}").into()))
                        .label(format!("{} {number}", tr(cx, "Revision")))
                        .ghost().compact().disabled(Some(number) == current_revision)
                        .on_click(move |_, window, cx| {
                            let state = state.clone();
                            window.open_dialog(cx, move |dialog, _, cx| {
                                let state = state.clone();
                                dialog.title(tr(cx, "Restore version"))
                                    .child(Label::new(tr(cx, "CalmMD will add the restored text as a new database revision.")))
                                    .footer(Button::new("restore-library-revision-confirm").label(tr(cx, "Restore"))
                                        .on_click(move |_, window, cx| {
                                            let result = state.update(cx, |state, cx| state.restore_library_revision(number, cx));
                                            if let Err(error) = result {
                                                state.update(cx, |state, cx| state.set_message(error, cx));
                                            }
                                            window.close_dialog(cx);
                                        }))
                            });
                        }));
                }
            } else {
                let versions = state
                    .active_ref()
                    .and_then(calmmd_core::core::document_ref::DocumentRef::file_path)
                    .and_then(|path| state.services().history.list(path).ok())
                    .unwrap_or_default();
                if versions.is_empty() {
                    column = column.child(div().px(px(12.)).child(
                        Label::new(tr(cx, "No saved versions")).text_color(theme.muted_foreground),
                    ));
                }
                for version in versions {
                    let state = self.state.clone();
                    let Some(path) = state.read(cx).active().map(str::to_owned) else {
                        break;
                    };
                    let caption = version
                        .name
                        .unwrap_or_else(|| tr(cx, "Saved version").into());
                    let id = version.id;
                    column = column.child(Button::new(ElementId::Name(format!("restore-version:{id}").into()))
                        .label(crate::locale::message(cx, &format!("Restore {caption}"))).ghost().compact()
                        .on_click(move |_, window, cx| {
                            let state = state.clone();
                            let path = path.clone();
                            let id = id.clone();
                            window.open_dialog(cx, move |dialog, _, cx| {
                                let state = state.clone();
                                let path = path.clone();
                                let id = id.clone();
                                dialog.title(tr(cx, "Restore version")).child(Label::new(tr(cx, "CalmMD will save the current text in history before restoring this version.")))
                                    .footer(Button::new("restore-version-confirm").label(tr(cx, "Restore")).on_click(move |_, window, cx| {
                                        let result = state.update(cx, |state, cx| state.restore_version(&path, &id, cx));
                                        if let Err(error) = result {
                                            state.update(cx, |state, cx| state.set_message(error, cx));
                                        }
                                        window.close_dialog(cx);
                                    }))
                            });
                        }));
                }
            }
            #[cfg(not(feature = "okfgraph-library"))]
            {
                let versions = state
                    .active_ref()
                    .and_then(calmmd_core::core::document_ref::DocumentRef::file_path)
                    .and_then(|path| state.services().history.list(path).ok())
                    .unwrap_or_default();
                if versions.is_empty() {
                    column = column.child(div().px(px(12.)).child(
                        Label::new(tr(cx, "No saved versions")).text_color(theme.muted_foreground),
                    ));
                }
                for version in versions {
                    let state = self.state.clone();
                    let Some(path) = state.read(cx).active().map(str::to_owned) else {
                        break;
                    };
                    let caption = version
                        .name
                        .unwrap_or_else(|| tr(cx, "Saved version").into());
                    let id = version.id;
                    column = column.child(Button::new(ElementId::Name(format!("restore-version:{id}").into()))
                    .label(crate::locale::message(cx, &format!("Restore {caption}"))).ghost().compact()
                    .on_click(move |_, window, cx| {
                        let state = state.clone();
                        let path = path.clone();
                        let id = id.clone();
                        window.open_dialog(cx, move |dialog, _, cx| {
                            let state = state.clone();
                            let path = path.clone();
                            let id = id.clone();
                            dialog.title(tr(cx, "Restore version")).child(Label::new(tr(cx, "CalmMD will save the current text in history before restoring this version.")))
                                .footer(Button::new("restore-version-confirm").label(tr(cx, "Restore")).on_click(move |_, window, cx| {
                                    let result = state.update(cx, |state, cx| state.restore_version(&path, &id, cx));
                                    if let Err(error) = result {
                                        state.update(cx, |state, cx| state.set_message(error, cx));
                                    }
                                    window.close_dialog(cx);
                                }))
                        });
                    }));
                }
            }
        }

        div()
            .v_flex()
            .size_full()
            .bg(sidebar_bg)
            .child(header)
            .child(nav)
            .child(div().mx_2().mb_1().border_t_1().border_color(border))
            .when_some(files_header, |panel, header| panel.child(header))
            .child(column)
    }
}

struct EditorPanel {
    state: Entity<WorkspaceState>,
    editor: MarkdownEditor,
    zoom: f32,
}

impl EditorPanel {
    fn new(state: Entity<WorkspaceState>, window: &mut Window, cx: &mut App) -> Self {
        let text = state.read(cx).text().to_owned();
        let editor = MarkdownEditor::new(window, cx, state.clone(), &text);
        Self {
            state,
            editor,
            zoom: 1.0,
        }
    }
}

impl EventEmitter<PanelEvent> for EditorPanel {}
impl Focusable for EditorPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.input.read(cx).focus_handle(cx)
    }
}
impl BasePanel for EditorPanel {
    fn panel_name(&self) -> &'static str {
        "Editor"
    }
}

impl Panel for EditorPanel {
    fn title(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Label::new(self.state.read(cx).title())
    }
}

impl Render for EditorPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (path, text, language, context) = {
            let state = self.state.read(cx);
            (
                state.active().map(str::to_owned),
                state.text().to_owned(),
                state.spell_language().map(str::to_owned),
                state.context().clone(),
            )
        };
        self.editor.sync_text(path.as_deref(), &text, window, cx);
        let show_numbers = line_numbers(cx);
        self.editor.input.update(cx, |input, cx| {
            input.set_line_number(show_numbers, window, cx)
        });
        self.editor
            .refresh_decorations(&context, &text, language.as_deref(), cx);
        div()
            .v_flex()
            .size_full()
            .when(self.state.read(cx).active().is_none(), |pane| {
                pane.child(Label::new(tr(cx, "Select a document, or create a new one.")).p_4())
            })
            .when(self.state.read(cx).active().is_some(), |pane| {
                pane.child(
                    Editor::new(&self.editor.input)
                        .text_size(rems(1.125 * self.zoom))
                        .h(gpui_kit::relative(1.0)),
                )
            })
    }
}

struct PreviewPanel {
    state: Entity<WorkspaceState>,
    platform: Arc<dyn Platform>,
    focus: FocusHandle,
    zoom: f32,
}

impl PreviewPanel {
    fn new(state: Entity<WorkspaceState>, platform: Arc<dyn Platform>, cx: &mut App) -> Self {
        Self {
            state,
            platform,
            focus: panel_focus(cx),
            zoom: 1.0,
        }
    }
}

impl EventEmitter<PanelEvent> for PreviewPanel {}
impl Focusable for PreviewPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl BasePanel for PreviewPanel {
    fn panel_name(&self) -> &'static str {
        "Preview"
    }
}

impl Panel for PreviewPanel {
    fn title(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Label::new(tr(cx, "Preview"))
    }
}

impl Render for PreviewPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.clone();
        let text = if state.read(cx).active().is_some() {
            state.read(cx).text().to_owned()
        } else {
            tr(cx, "Select a document, or create a new one.").to_owned()
        };
        let view = preview::view(&text, state.clone(), self.platform.clone(), cx)
            .on_link_click(move |url, _, _window, cx| {
                let target = url.to_string();
                state.update(cx, |state, cx| state.open_link(&target, cx));
            });
        let _ = window;
        div()
            .size_full()
            .px(px(36.0))
            .pt(px(38.0))
            .text_size(rems(1.125 * self.zoom))
            .font_family("Georgia")
            .child(view)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusMenu {
    Spelling,
    Appearance,
}

struct StatusPanel {
    state: Entity<WorkspaceState>,
    focus: FocusHandle,
    open_menu: Option<StatusMenu>,
}

impl StatusPanel {
    fn new(state: Entity<WorkspaceState>, cx: &mut App) -> Self {
        Self {
            state,
            focus: panel_focus(cx),
            open_menu: None,
        }
    }

    fn open_menu(&mut self, menu: StatusMenu, cx: &mut Context<Self>) {
        self.open_menu = Some(menu);
        cx.notify();
    }

    fn reflect_menu(&mut self, menu: StatusMenu, open: bool, cx: &mut Context<Self>) {
        if open {
            self.open_menu(menu, cx);
        } else if self.open_menu == Some(menu) {
            self.open_menu = None;
            cx.notify();
        }
    }

    fn spelling_dropdown(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let state = self.state.clone();
        let status = cx.entity().downgrade();
        let button_label = state.read(cx).spell_language().map(str::to_owned)
            .unwrap_or_else(|| tr(cx, "Spelling off").into());
        Button::new("cycle-spell")
            .small()
            .ghost()
            .tooltip(tr(cx, "Spelling Language"))
            .accessibility_label(tr(cx, "Spelling Language"))
            .child(floating::trigger_label(button_label))
            .floating_dropdown_aligned(Anchor::BottomRight, move |menu, _, cx| {
                spelling_menu(menu, &state, cx)
            })
            .open(self.open_menu == Some(StatusMenu::Spelling))
            .on_open_change(move |open, _, cx| {
                let _ = status.update(cx, |status, cx| status.reflect_menu(StatusMenu::Spelling, *open, cx));
            })
    }

    fn appearance_dropdown(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        use gpui_kit::{assets::IconName, component::Icon};

        let status = cx.entity().downgrade();
        Button::new("toggle-theme")
            .tooltip(tr(cx, "Appearance"))
            .accessibility_label(tr(cx, "Appearance"))
            .small()
            .ghost()
            .child(
                div().h_flex().items_center().gap_1()
                    .child(Icon::new(IconName::Palette).small())
                    .child(Icon::new(IconName::ChevronDown).xsmall()),
            )
            .floating_dropdown_aligned(Anchor::BottomRight, appearance_menu)
            .open(self.open_menu == Some(StatusMenu::Appearance))
            .on_open_change(move |open, _, cx| {
                let _ = status.update(cx, |status, cx| {
                    status.reflect_menu(StatusMenu::Appearance, *open, cx)
                });
            })
    }
}

fn spelling_menu(mut menu: PopupMenu, state: &Entity<WorkspaceState>, cx: &App) -> PopupMenu {
    use gpui_kit::component::menu::PopupMenuItem;

    let dictionaries = match calmmd_core::core::spell::dictionaries(state.read(cx).context()) {
        Ok(dictionaries) => dictionaries,
        Err(error) => return menu.label(crate::locale::message(cx, &error)),
    };
    let selected = state.read(cx).spell_language();
    for dictionary in dictionaries.into_iter().filter(|dictionary| dictionary.installed) {
        if let Some(language) = dictionary.languages.first().cloned() {
            let state = state.clone();
            menu = menu.item(
                PopupMenuItem::new(dictionary.label)
                    .checked(selected == Some(language.as_str()))
                    .on_click(move |_, _, cx| {
                        state.update(cx, |state, cx| state.set_spell_language(Some(language.clone()), cx));
                    }),
            );
        }
    }
    let state = state.clone();
    menu.separator().item(
        PopupMenuItem::new(tr(cx, "Turn off spell check"))
            .checked(selected.is_none())
            .on_click(move |_, _, cx| {
                state.update(cx, |state, cx| state.set_spell_language(None, cx))
            }),
    ).scrollable(true)
}

fn appearance_menu(menu: PopupMenu, _window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    use gpui_kit::component::{menu::PopupMenuItem, slider::{Slider, SliderEvent, SliderState}};

    let slider = PopupMenuItem::element(|window, cx| {
        let state = window.use_keyed_state("appearance-scale", cx, |window, cx| {
            let slider = cx.new(|cx| SliderState::new()
                .min(theme::MIN_TEXT_SCALE as f32)
                .max(theme::MAX_TEXT_SCALE as f32)
                .step(5.)
                .default_value(theme::text_scale(cx) as f32));
            let subscription = window.subscribe(&slider, cx, |_, event, _, cx| {
                match event {
                    SliderEvent::Change(value) => theme::set_text_scale(cx, value.start() as u32),
                    SliderEvent::Release(_) => theme::save_text_scale(cx),
                }
            });
            (slider, subscription)
        });
        div()
            .id("appearance-scale-control")
            .v_flex()
            .w(rems(14.))
            .gap_1()
            .py_1()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(div().h_flex().justify_between()
                .child(Label::new(tr(cx, "Text size")))
                .child(Label::new(format!("{}%", theme::text_scale(cx)))))
            .child(Slider::new(&state.read(cx).0).accessibility_label(tr(cx, "Text size")))
    });

    let selected = theme::selected(cx);
    let mut menu = menu.item(slider).separator();
    for dark in [false, true] {
        if dark {
            menu = menu.separator();
        }
        for &(id, label, _) in theme::PALETTES.iter().filter(|entry| entry.2 == dark) {
            menu = menu.item(PopupMenuItem::element(move |_, cx| {
                div().h_flex().items_center().gap_2()
                    .children(theme::swatches(id, dark).into_iter().map(|color| {
                        div().size(px(10.)).rounded_full().border_1()
                            .border_color(Theme::global(cx).border).bg(color)
                    }))
                    .child(label)
            }).checked(selected == id).on_click(move |_, _, cx| theme::choose(cx, id)));
        }
    }
    menu.scrollable(false)
}

impl EventEmitter<PanelEvent> for StatusPanel {}
impl Focusable for StatusPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl BasePanel for StatusPanel {
    fn panel_name(&self) -> &'static str {
        "calmmd-status".into()
    }
}

impl Panel for StatusPanel {
    fn title(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Label::new(tr(cx, "Status"))
    }
}

impl Render for StatusPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let conflict = state.conflict();
        let missing_file = state.missing_conflict_file();
        let text = state.text();
        let words = text.split_whitespace().count();
        let chars = text.chars().count();
        let lines = text.lines().count().max(1);
        let save_status = if state.conflict() {
            if matches!(
                state.active_ref(),
                Some(calmmd_core::core::document_ref::DocumentRef::Library { .. })
            ) {
                "Library conflict"
            } else {
                "Changed on disk"
            }
        } else {
            match state.autosave_status() {
                "dirty" => "Edited",
                "saving" => "Saving…",
                "error" => "Couldn’t save, retrying",
                _ => "Saved",
            }
        };
        let message = crate::locale::message(cx, state.message());
        let mut right = div()
            .h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(12.0))
            .child(
                Label::new(format!(
                    "{words} {}  ·  {chars} {}  ·  {lines} {}",
                    tr(cx, "words"),
                    tr(cx, "characters"),
                    tr(cx, "lines")
                ))
                .whitespace_nowrap(),
            )
            .child(
                Button::new("line-number-toggle")
                    .icon(gpui_kit::assets::IconName::ListOrdered)
                    .accessibility_label(tr(cx, "Line Numbers"))
                    .tooltip(tr(cx, "Line Numbers"))
                    .ghost()
                    .small()
                    .when(line_numbers(cx), |button| {
                        button.bg(Theme::global(cx).selection)
                    })
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(ToggleLineNumbers), cx)
                    }),
            )
            .child(self.spelling_dropdown(cx))
            .child(self.appearance_dropdown(cx));
        if conflict {
            right = right
                .child(
                    Button::new("keep-mine").small()
                        .label(tr(cx, "Keep mine"))
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(KeepMine), cx);
                        }),
                )
                .child(
                    Button::new("load-theirs").small()
                        .label(tr(
                            cx,
                            if missing_file {
                                "Discard draft"
                            } else {
                                "Load theirs"
                            },
                        ))
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(LoadTheirs), cx);
                        }),
                );
        }
        div()
            .h_flex()
            .items_center()
            .gap(px(12.0))
            .px(px(10.0))
            .size_full()
            .child(Label::new(tr(cx, save_status)).flex_shrink_0().whitespace_nowrap())
            .child(
                Label::new(message)
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(Theme::global(cx).muted_foreground),
            )
            .child(right)
    }
}

#[cfg(test)]
mod tests {
    use super::app_menus;

    #[test]
    fn first_window_uses_the_core_main_label() {
        assert_eq!(super::window_label(0), "main");
        assert_eq!(super::window_label(1), "window-2");
    }

    #[test]
    fn table_dialog_validates_dimensions_and_preserves_selected_text() {
        assert!(super::markdown_table("0 x 2", "").is_err());
        assert!(super::markdown_table("3 x 300", "").is_err());
        let table = super::markdown_table("3 x 2", "one|two").unwrap();
        let lines = table.trim().lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[1], "| --- | --- | --- |");
        assert!(lines[2].contains(r"one\|two"));
    }

    #[test]
    fn app_menus_cover_file_edit_and_view_actions() {
        let menus = app_menus();
        assert_eq!(
            menus
                .iter()
                .map(|menu| menu.name.to_string())
                .collect::<Vec<_>>(),
            ["File", "Edit", "View", "Insert", "Format", "Tools", "Help"]
        );
        let edit_labels = menus[1]
            .items
            .iter()
            .filter_map(|item| match item {
                gpui_kit::MenuItem::Action { name, .. } => Some(name.to_string()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(edit_labels.contains(&"Copy Markdown".to_owned()));
    }
}
