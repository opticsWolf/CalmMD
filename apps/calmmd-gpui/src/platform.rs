//! Capability seams for GPUI. UI views never call platform APIs directly.

use crate::locale::translate;
use gpui_kit::{App, ClipboardItem, Window};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
};

type FolderPicker = Pin<Box<dyn Future<Output = Option<PathBuf>>>>;

/// Desktop capabilities the shell needs. Each method has a tiny, testable surface.
#[allow(dead_code)]
pub trait Platform: Send + Sync {
    fn open_folder(&self, parent: &Window, current: Option<&Path>) -> FolderPicker;
    fn open_file(&self) -> Option<PathBuf>;
    fn open_library_backup(&self) -> Option<PathBuf> {
        None
    }
    fn open_image(&self) -> Option<PathBuf> {
        None
    }
    fn save_file(&self, default_name: &str) -> Option<PathBuf>;
    fn open_original(&self, path: &Path) -> Result<(), String>;
    fn reveal(&self, path: &Path) -> Result<(), String>;
    fn open_url(&self, url: &str, cx: &mut App);
    fn copy(&self, text: &str, cx: &mut App);
}

/// Native implementation backed by `rfd` and OS reveal commands.
#[allow(dead_code)]
pub struct NativePlatform;

impl Platform for NativePlatform {
    fn open_folder(&self, parent: &Window, current: Option<&Path>) -> FolderPicker {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_parent(parent)
            .set_title(translate("Select a folder"));
        if let Some(current) = current {
            dialog = dialog.set_directory(current);
        }
        let picked = dialog.pick_folder();
        Box::pin(async move { picked.await.map(|folder| folder.path().to_path_buf()) })
    }

    fn open_file(&self) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title(translate("Open a document"))
            .add_filter(
                translate("Supported documents"),
                &[
                    "md", "markdown", "mdown", "mkd", "mdx", "txt", "pdf", "docx", "pptx", "xls",
                    "xlsx", "xlsb", "ods",
                ],
            )
            .add_filter(
                "Markdown",
                &["md", "markdown", "mdown", "mkd", "mdx", "txt"],
            )
            .pick_file()
    }

    fn open_library_backup(&self) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title(translate("Restore library backup"))
            .add_filter("CalmMD library backup", &["json"])
            .pick_file()
    }

    fn open_image(&self) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title(translate("Select an image"))
            .add_filter(
                translate("Image"),
                &[
                    "png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "ico", "avif",
                ],
            )
            .pick_file()
    }

    fn save_file(&self, default_name: &str) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title(translate("Save file"))
            .set_file_name(default_name)
            .save_file()
    }

    fn open_original(&self, path: &Path) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            use std::ptr::{null, null_mut};
            use windows_sys::Win32::UI::{
                Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL,
            };

            // Convert canonical Windows paths to the form expected by the shell.
            let path = path.to_str().ok_or("Invalid original file path.")?;
            let path = if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
                format!(r"\\{unc}")
            } else {
                path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
            };
            let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
            // SAFETY: The path is NUL-terminated and lives through the call.
            let result = unsafe {
                ShellExecuteW(
                    null_mut(),
                    null(),
                    wide.as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                )
            } as isize;
            if result <= 32 {
                return Err(format!(
                    "Windows could not open the original file ({result})."
                ));
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let command = if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            };
            std::process::Command::new(command)
                .arg(path)
                .spawn()
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn reveal(&self, path: &Path) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            std::process::Command::new("explorer")
                .arg("/select,")
                .arg(path)
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open")
                .arg("-R")
                .arg(path)
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            let target = path.parent().unwrap_or(path);
            std::process::Command::new("xdg-open")
                .arg(target)
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn open_url(&self, url: &str, cx: &mut App) {
        if safe_external_url(url) {
            cx.open_url(url);
        }
    }

    fn copy(&self, text: &str, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
    }
}

/// Only hand browser-safe schemes to the OS. Markdown links are resolved in the core first, so
/// `file:` and `javascript:` URLs here are unexpected and are ignored.
pub fn safe_external_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}

/// In-memory platform for tests and headless service checks.
#[allow(dead_code)]
#[derive(Default)]
pub struct MemoryPlatform;

impl Platform for MemoryPlatform {
    fn open_folder(&self, _parent: &Window, _current: Option<&Path>) -> FolderPicker {
        Box::pin(async { None })
    }

    fn open_file(&self) -> Option<PathBuf> {
        None
    }

    fn save_file(&self, _default_name: &str) -> Option<PathBuf> {
        None
    }

    fn open_original(&self, _path: &Path) -> Result<(), String> {
        Ok(())
    }

    fn reveal(&self, _path: &Path) -> Result<(), String> {
        Ok(())
    }

    fn open_url(&self, _url: &str, _cx: &mut App) {}

    fn copy(&self, _text: &str, _cx: &mut App) {}
}

#[cfg(test)]
mod tests {
    use super::safe_external_url;

    #[test]
    fn only_safe_external_schemes_are_opened() {
        assert!(safe_external_url("https://example.test/note"));
        assert!(safe_external_url("mailto:ada@example.test"));
        assert!(!safe_external_url("javascript:alert(1)"));
        assert!(!safe_external_url("file:///C:/secret.txt"));
    }
}
