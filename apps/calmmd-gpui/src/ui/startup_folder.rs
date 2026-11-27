use super::*;
use crate::startup::{self, Prompt};
use gpui_kit::component::checkbox::Checkbox;
use std::{
    cell::{Cell, RefCell},
    fs,
    path::PathBuf,
    rc::Rc,
};

pub(super) fn register(cx: &mut App, windows: &WindowList) {
    let windows = windows.clone();
    cx.on_action(move |_: &StartupFolder, cx| {
        let Some(entry) = active_entry(&windows, cx) else {
            return;
        };
        after_window_action(cx, entry.handle, move |window, cx| {
            show(&entry.view, None, window, cx);
        });
    });
}

fn save_folder(
    state: &Entity<WorkspaceState>,
    path: &Path,
    create: bool,
    copy_samples: bool,
    cx: &mut App,
) -> Result<(), String> {
    if create {
        fs::create_dir_all(path).map_err(|error| calmmd_core::fsops::describe(&error))?;
    }
    let root = startup::available_folder(path)?;
    let samples = copy_samples
        .then(|| startup::copy_samples(&root))
        .transpose()
        .map_err(|error| calmmd_core::fsops::describe(&error))?;
    startup::set_preference(state.read(cx).context(), Some(&root))?;
    state.update(cx, |state, cx| {
        if state.root().is_none() {
            state.add_folder(root, cx)?;
        } else if copy_samples {
            state.refresh_documents();
        }
        let message = samples.map_or_else(
            || "Startup folder saved".to_owned(),
            |path| format!("Trail Workshop copied to {}", path.display()),
        );
        state.set_message(message, cx);
        Ok(())
    })
}

fn finish(
    result: Result<(), String>,
    error: &RefCell<Option<String>>,
    window: &mut Window,
    cx: &mut App,
) {
    match result {
        Ok(()) => window.close_dialog(cx),
        Err(message) => {
            *error.borrow_mut() = Some(message);
            window.refresh();
        }
    }
}

pub(super) fn show(
    view: &Entity<AppView>,
    prompt: Option<Prompt>,
    window: &mut Window,
    cx: &mut App,
) {
    #[cfg(feature = "okfgraph-library")]
    let view_entity = view.clone();
    let view = view.read(cx);
    let state = view.state.clone();
    let platform = view.platform.clone();
    let suggested = startup::suggested_folder();
    let first_run = matches!(prompt, Some(Prompt::FirstRun));
    let preference = startup::preference(state.read(cx).context());
    let library_preferred = startup::library_preferred(state.read(cx).context());
    let saved = match &prompt {
        Some(Prompt::Unavailable(path, _)) => Some(path.clone()),
        _ => preference
            .as_ref()
            .ok()
            .and_then(|value| value.as_deref())
            .filter(|path| !path.is_empty() && *path != "@okfgraph-library")
            .map(PathBuf::from),
    };
    let unavailable = saved
        .as_deref()
        .is_some_and(|path| startup::available_folder(path).is_err());
    let error = Rc::new(RefCell::new(match prompt {
        Some(Prompt::Unavailable(_, error)) => {
            Some(format!("{}\n{error}", tr(cx, "Startup folder unavailable")))
        }
        Some(Prompt::Error(error)) => Some(error),
        _ => preference.err(),
    }));
    let copy = Rc::new(Cell::new(false));

    window.open_dialog(cx, move |dialog, _, cx| {
        let mut contents = div().v_flex().gap_2().child(Label::new(tr(
            cx,
            "CalmMD opens this folder or the library when there is no workspace to restore.",
        )));
        if let Some(path) = &saved {
            contents = contents
                .child(Label::new(tr(cx, "Current folder")))
                .child(path.display().to_string());
        } else if library_preferred {
            contents = contents
                .child(Label::new(tr(cx, "Current startup target")))
                .child(tr(cx, "OKFGraph Library"));
        } else if let Some(path) = &suggested {
            contents = contents
                .child(Label::new(tr(cx, "Suggested folder")))
                .child(path.display().to_string());
        }
        if let Some(message) = error.borrow().as_deref() {
            contents = contents.child(
                div()
                    .text_color(Theme::global(cx).danger)
                    .child(message.to_owned()),
            );
        }
        let copy_checkbox = copy.clone();
        contents = contents.child(
            Checkbox::new("copy-startup-samples")
                .label(tr(cx, "Copy Trail Workshop sample notes"))
                .checked(copy.get())
                .on_change(move |checked, window, _| {
                    copy_checkbox.set(*checked);
                    window.refresh();
                }),
        );

        let picker_seed = saved
            .as_deref()
            .filter(|path| path.is_dir())
            .or_else(|| state.read(cx).active_root().map(Path::new))
            .or_else(|| {
                suggested
                    .as_deref()
                    .and_then(Path::parent)
                    .filter(|path| path.is_dir())
            })
            .map(Path::to_path_buf);
        let (choose_state, choose_error, choose_copy, platform) =
            (state.clone(), error.clone(), copy.clone(), platform.clone());
        let mut actions = div().h_flex().flex_wrap().gap_2().child(
            Button::new("choose-startup-folder")
                .label(tr(cx, "Choose Folder"))
                .primary()
                .on_click(move |_, window, cx| {
                    let handle = window.window_handle();
                    let picked = platform.open_folder(window, picker_seed.as_deref());
                    let (state, error, copy) = (
                        choose_state.clone(),
                        choose_error.clone(),
                        choose_copy.get(),
                    );
                    cx.spawn(async move |cx| {
                        let Some(path) = picked.await else { return };
                        let _ = handle.update(cx, |_, window, cx| {
                            let result = save_folder(&state, &path, false, copy, cx);
                            finish(result, &error, window, cx);
                        });
                    })
                    .detach();
                }),
        );
        #[cfg(feature = "okfgraph-library")]
        {
            let (view, state, error) = (view_entity.clone(), state.clone(), error.clone());
            actions = actions.child(
                Button::new("use-library-startup")
                    .label(tr(cx, "Use Library at Startup"))
                    .on_click(move |_, window, cx| {
                        let result = startup::set_library_preference(state.read(cx).context());
                        let open_library = result.is_ok();
                        finish(result, &error, window, cx);
                        if open_library {
                            super::library::open_default(&view, window, cx);
                        }
                    }),
            );
        }
        if let Some(path) = suggested.clone().filter(|_| saved.is_none()) {
            let (state, error, copy) = (state.clone(), error.clone(), copy.clone());
            actions = actions.child(
                Button::new("use-suggested-folder")
                    .label(tr(cx, "Use Suggested Folder"))
                    .on_click(move |_, window, cx| {
                        let result = save_folder(&state, &path, true, copy.get(), cx);
                        finish(result, &error, window, cx);
                    }),
            );
        }
        if let Some(path) = saved.clone().filter(|_| unavailable) {
            let (state, error, copy) = (state.clone(), error.clone(), copy.clone());
            actions = actions.child(
                Button::new("retry-startup-folder")
                    .label(tr(cx, "Retry"))
                    .on_click(move |_, window, cx| {
                        let result = save_folder(&state, &path, false, copy.get(), cx);
                        finish(result, &error, window, cx);
                    }),
            );
        }

        let (clear_state, clear_error) = (state.clone(), error.clone());
        let mut footer = div().h_flex().justify_end().gap_2();
        if first_run || saved.is_some() || library_preferred {
            footer = footer.child(
                Button::new("clear-startup-folder")
                    .label(tr(
                        cx,
                        if first_run {
                            "Skip Setup"
                        } else {
                            "Clear Startup Folder"
                        },
                    ))
                    .on_click(move |_, window, cx| {
                        let result = startup::set_preference(clear_state.read(cx).context(), None);
                        if result.is_ok() && !first_run {
                            clear_state.update(cx, |state, cx| {
                                state.set_message("Startup folder cleared".into(), cx)
                            });
                        }
                        finish(result, &clear_error, window, cx);
                    }),
            );
        }
        if !first_run {
            footer = footer.child(
                Button::new("close-startup-folder")
                    .label(tr(cx, "Close"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            );
        }

        dialog
            .title(tr(cx, "Startup Folder"))
            .close_button(!first_run)
            .overlay_closable(false)
            .keyboard(!first_run)
            .child(contents.child(actions))
            .footer(footer)
    });
}
