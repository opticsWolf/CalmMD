use super::*;
use gpui_kit::{
    assets::IconName,
    component::{
        button::{Button, ButtonVariants},
        menu::{PopupMenu, PopupMenuItem},
        Sizable,
    },
};

/// In-window menu bar with click-triggered dropdowns and GPUI Kit icons.
pub(super) struct MenuBar {
    menus: Vec<OwnedMenu>,
    state: Entity<WorkspaceState>,
}

impl MenuBar {
    pub(super) fn new(
        menus: Vec<OwnedMenu>,
        state: Entity<WorkspaceState>,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|_| Self { menus, state })
    }

    pub(super) fn reload(&mut self, menus: Vec<OwnedMenu>, cx: &mut Context<Self>) {
        self.menus = menus;
        cx.notify();
    }
}

impl Render for MenuBar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut row = div().h_flex().h_full().items_center().gap_x_1();
        for (index, menu) in self.menus.iter().enumerate() {
            let title = menu.name.clone();
            let items = menu.items.clone();
            let state = self.state.clone();
            let trigger = Button::new(("app-menu", index))
                .small()
                .py_0p5()
                .compact()
                .ghost()
                .label(title);
            row = row.child(trigger.floating_dropdown(move |menu, window, cx| {
                build_items(menu, items.clone(), &state, window, cx).scrollable(false)
            }));
        }
        row
    }
}

fn build_items(
    mut popup: PopupMenu,
    items: Vec<OwnedMenuItem>,
    state: &Entity<WorkspaceState>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    for item in items {
        popup = match item {
            OwnedMenuItem::Action { action, .. } if action.as_any().is::<ChooseLanguage>() => {
                let state = state.clone();
                popup.submenu_with_icon(
                    Some(IconName::Languages.into()),
                    tr(cx, "Spelling Language"),
                    window,
                    cx,
                    move |menu, _, cx| spelling_menu(menu, &state, cx),
                )
            }
            OwnedMenuItem::Action { action, .. } if action.as_any().is::<Appearance>() => popup
                .submenu_with_icon(
                    Some(IconName::Palette.into()),
                    tr(cx, "Appearance"),
                    window,
                    cx,
                    appearance_menu,
                ),
            OwnedMenuItem::Action {
                name,
                action,
                checked,
                disabled,
                ..
            } => popup.item(
                PopupMenuItem::new(name)
                    .icon(icon_for_action(action.as_ref()))
                    .action(action.boxed_clone())
                    .checked(checked)
                    .disabled(disabled),
            ),
            OwnedMenuItem::Separator => popup.separator(),
            OwnedMenuItem::Submenu(submenu) => {
                let submenu_items = submenu.items.clone();
                let state = state.clone();
                let icon = icon_for_submenu(submenu.name.as_ref());
                popup.submenu_with_icon(
                    Some(icon.into()),
                    submenu.name,
                    window,
                    cx,
                    move |popup, window, cx| {
                        build_items(popup, submenu_items.clone(), &state, window, cx)
                    },
                )
            }
            OwnedMenuItem::SystemMenu(_) => popup,
        };
    }
    popup
}

fn icon_for_submenu(name: &str) -> IconName {
    match name {
        "Export" | "Exportieren" => IconName::FileDown,
        "Table" | "Tabelle" => IconName::Table,
        _ => IconName::Ellipsis,
    }
}

fn icon_for_action(action: &dyn Action) -> IconName {
    let action = action.as_any();
    macro_rules! icon {
        ($action:ty, $icon:ident) => {
            if action.is::<$action>() {
                return IconName::$icon;
            }
        };
    }

    icon!(NewWindow, PanelsTopLeft);
    icon!(NewDocument, FilePlus);
    icon!(NewTab, FilePlus);
    icon!(OpenFile, FileText);
    icon!(OpenFolder, FolderOpen);
    icon!(RecentFolders, Clock3);
    icon!(ParentFolder, FolderUp);
    icon!(StartupFolder, House);
    icon!(Spaces, Layers);
    #[cfg(feature = "okfgraph-library")]
    icon!(library::OpenLibrary, Database);
    icon!(SaveDocument, Save);
    icon!(SaveAs, CopyPlus);
    icon!(SaveVersion, BookmarkPlus);
    icon!(ShowHistory, FileClock);
    icon!(CloseDocument, X);
    icon!(ReopenDocument, RotateCcw);
    icon!(CloseFolder, FolderX);
    icon!(ExportPdf, FileDown);
    icon!(ExportHtml, FileCode);
    icon!(ExportDocx, FileDown);
    icon!(ExportXlsx, FileDown);
    icon!(ExportPptx, FileDown);
    icon!(CopyHtml, CodeXml);
    icon!(StartMcp, Network);
    icon!(StopMcp, Network);
    icon!(NewMcpToken, KeyRound);
    icon!(RevealDocument, FolderSearch);
    icon!(Quit, LogOut);

    icon!(UndoDocument, Undo2);
    icon!(RedoDocument, Redo2);
    icon!(EditorCut, Scissors);
    icon!(EditorCopy, Copy);
    icon!(EditorPaste, ClipboardPaste);
    icon!(EditorSelectAll, SquareCheck);
    icon!(EditorFind, Search);
    icon!(GoToLine, Hash);
    icon!(ShowSearch, Search);
    icon!(CopyMarkdown, FileText);

    icon!(ViewSource, Code);
    icon!(ToggleLineNumbers, ListOrdered);
    icon!(ViewLive, FilePen);
    icon!(ViewSplit, Columns2);
    icon!(ViewPreview, Eye);
    icon!(ToggleResearch, MessageSquarePlus);
    icon!(ShowFiles, FolderTree);
    icon!(ShowOutline, ListTree);
    icon!(Appearance, Palette);
    icon!(ToggleSidebar, PanelLeft);
    icon!(ToggleToolbar, Rows3);
    icon!(CustomizeToolbar, Settings2);
    icon!(ZoomIn, ZoomIn);
    icon!(ZoomOut, ZoomOut);
    icon!(ZoomReset, RotateCcw);
    icon!(NextWindow, SquareArrowRight);
    icon!(CloseWindow, X);

    icon!(FormatLink, Link);
    icon!(InsertTable, Table);
    icon!(InsertCodeBlock, SquareCode);
    icon!(InsertMath, Sigma);
    icon!(ImageFile, Image);
    icon!(ImageLink, ImagePlus);
    icon!(ImageLocation, FolderOpen);
    icon!(InsertMermaid, Workflow);
    icon!(InsertFootnote, MessageSquareQuote);
    icon!(InsertRule, Minus);

    icon!(FormatBold, Bold);
    icon!(FormatItalic, Italic);
    icon!(FormatStrike, Strikethrough);
    icon!(FormatCode, Code);
    icon!(HighlightText, Highlighter);
    icon!(FormatHeading, Heading);
    icon!(ChooseHeading, Heading1);
    icon!(FormatList, List);
    icon!(OrderedList, ListOrdered);
    icon!(FormatTask, ListTodo);
    icon!(FormatQuote, TextQuote);
    icon!(table::TableEdit, Table);

    icon!(ChooseLanguage, Languages);
    icon!(InterfaceLanguage, Languages);
    icon!(CommandPalette, Command);
    icon!(FilePalette, FileSearch);
    icon!(HeadingPalette, ListTree);
    icon!(ToggleSpelling, SpellCheck);
    icon!(HelpShortcuts, Keyboard);
    icon!(HelpWelcome, House);
    icon!(HelpMarkdown, BookOpen);
    icon!(About, Info);

    IconName::Ellipsis
}
