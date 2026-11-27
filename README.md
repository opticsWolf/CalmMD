<p align="center">
  <a href="https://amilcarmalave.github.io/CalmMD/"><img src="docs/screenshots/banner.png" alt="CalmMD: Markdown, calmly. A free, open-source Markdown editor." width="100%"></a>
</p>

<p align="center">
  <a href="../../releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/amilcarmalave/CalmMD?style=flat-square&color=e8a23b&label=release"></a>
  <a href="LICENSE"><img alt="MIT License" src="https://img.shields.io/badge/license-MIT-1f2a44?style=flat-square"></a>
  <img alt="Windows, macOS and Linux" src="https://img.shields.io/badge/platforms-Windows%20%C2%B7%20macOS%20%C2%B7%20Linux-1f2a44?style=flat-square">
  <a href="../../actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/amilcarmalave/CalmMD/ci.yml?branch=main&style=flat-square&label=tests"></a>
</p>

<p align="center">
  <strong><a href="../../releases/latest">Download</a></strong> ·
  <a href="https://amilcarmalave.github.io/CalmMD/">Website</a> ·
  <a href="#features">Features</a> ·
  <a href="#building-from-source">Build from source</a> ·
  <a href="CONTRIBUTING.md">Contribute</a>
</p>

**CalmMD is a quiet place to write.** Type Markdown and watch it become a beautiful page, then
export a PDF worth sending. Your notes stay plain `.md` files in your own folders. There's no
account, no tracking and no paid tier: every feature is free, for everyone. Desktop builds use a
native GPUI Kit shell with no embedded browser.

- **Live mode** renders as you type and shows the Markdown only where your cursor is, so you write in a
  finished page without losing control of the source.
- **Split view with scroll sync that actually lines up.** Every rendered block is mapped to its
  source lines, so images, tables and code stay aligned in both directions.
- **PDFs worth sending.** Page numbers, running headers, a table of contents with real page numbers, cover
  pages and four templates. No LaTeX.
- **Your files, forever.** They read the same on GitHub, in Obsidian, in VS Code or in Notepad. Sync them with
  Dropbox, iCloud or OneDrive, keep them in Git. Nothing to import, nothing locked in.

<table>
<tr>
<td colspan="2"><img src="docs/screenshots/live-light.png" alt="Live mode: the page renders as you type, and the Markdown shows only where the cursor is"></td>
</tr>
<tr>
<td colspan="2" align="center"><sub><b>Live mode:</b> a finished page as you type. The Markdown (here <code>**bold**</code>) appears only where your cursor is</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/screenshots/split-light.png" alt="Split view: the Markdown source beside the rendered page"></td>
<td width="50%"><img src="docs/screenshots/split-dark.png" alt="Split view in GitHub Dark with the GitHub document style"></td>
</tr>
<tr>
<td align="center"><sub>Split view with accurate scroll sync</sub></td>
<td align="center"><sub>GitHub Dark with the GitHub document style</sub></td>
</tr>
<tr>
<td><img src="docs/screenshots/pdf-export.png" alt="PDF export with templates and a cover page"></td>
<td><img src="docs/screenshots/palette.png" alt="The command palette in the Midnight theme"></td>
</tr>
<tr>
<td align="center"><sub>PDF export with templates and a cover page</sub></td>
<td align="center"><sub>Every command one keystroke away</sub></td>
</tr>
</table>

## Features

| | |
|---|---|
| **Four views** | Source · Live · Split · Preview (`Ctrl/⌘+E` to cycle). Enter starts a new paragraph, so files read the same on GitHub |
| **Writing** | Tables you type into in Live mode (Tab and Enter move between cells; add rows and columns from a small toolbar), task lists, footnotes, `==highlight==`, any text or highlight colour, sub/superscript, GitHub-style callouts, front matter, HTML, KaTeX math, Mermaid diagrams, syntax-highlighted code, video embeds |
| **Images** | Paste or drop images: they're saved in an `assets` folder next to the note and linked relatively. Drag to resize, align left, center or right, all in standard Markdown (`![Photo\|300\|center](photo.png)`) |
| **Drawings** | Sketch with [Excalidraw](https://excalidraw.com) right in the app (Insert → Drawing, or `/drawing`). Each drawing is its own `.excalidraw.svg` file next to your notes: a picture that shows on GitHub and anywhere else, with the editable drawing inside. Double-click it to edit |
| **Files** | A folder sidebar with favourites, outline and tabs that come back after a restart. Drawings, pictures, PDFs, CSV and code open in tabs next to your notes. `.txt` files open as plain text |
| **File history** | Earlier versions of each file, saved when you ask (Save Version), or every time you close a changed file if you turn that on. Compare side by side and restore in one click. Versions stay in the app's data, never in your folders; the History tab shows how much space they use and clears them |
| **Links and search** | Search every note in a folder (`Ctrl/⌘+Shift+F`). `[[` links to any file, `[[Note#` to a heading in another note (or right-click a heading to copy a link to it), plus `[[Wiki links]]` and "Linked from" for the open note |
| **Spaces** | Save a window (folder, tabs, layout) as a Space and switch with `Ctrl/⌘+Alt+O`, or open Spaces in their own windows |
| **Finding things** | Command palette (`Ctrl/⌘+Shift+P`), go to file (`Ctrl/⌘+P`), line (`:`), heading (`@`), and `/` on an empty line to insert anything |
| **Export and share** | PDF with templates (Standard, Report, Academic, Minimal) and cover pages, standalone HTML, Copy as HTML, a note with its images as one file or a `.zip`, and Word/ODT/EPUB when [Pandoc](https://pandoc.org) is installed |
| **Local MCP server** | Opt-in, loopback-only MCP endpoint so an AI client can read, rename, reorganise, write and export notes through CalmMD’s live document state (no account, no cloud). See [`docs/MCP.md`](docs/MCP.md) and [client setup](docs/MCP-CLIENT-SETUP.md) |
| **Looks** | Fifteen colour themes, from Snow and Paper to Solarized, Fjord and Nightshade, with separate light and dark choices; five document styles (Book, Studio, Clear, GitHub, Typewriter); text width from narrow to full; your own CSS themes |
| **Paste** | Formatted text from a web page, Word or Google Docs becomes Markdown (headings, bold, links, lists, tables); Paste as Plain Text (`Ctrl/⌘+Shift+V`) keeps just the text |
| **Safety** | Autosave with crash-safe atomic writes, drafts for untitled notes, and it never overwrites changes made by other apps |

### OKFGraph Library

Build CalmMD with the `okfgraph-library` feature to try **File → OKFGraph Library**. The
prototype uses OKFGraph's public Rust API for concept reads and ingestion; virtual paths,
source mappings, revision metadata, and bookmarks use OKFGraph custom `extra` fields. See the
[integration plan](docs/OKFGRAPH-INTEGRATION-PLAN.md) for current API limits and remaining work
for multi-folder watching and graph search.

### Research agent

The optional Research pane connects Rig directly to CalmMD's open folders and the active
OKFGraph database. Build it with `cargo build -p calmmd-gpui --features research-agent`; this
feature requires Rust 1.97.1 or later, while the ordinary app build keeps the workspace's Rust
1.95 minimum. Ollama on the local server is the default provider (`qwen3:8b`); set
`OLLAMA_API_BASE_URL` or `CALMMD_RESEARCH_MODEL` to use another endpoint or tool-capable model.
OpenAI is available by switching providers and uses `OPENAI_API_KEY`; `CALMMD_RESEARCH_PROVIDER=openai`
and `CALMMD_RESEARCH_MODEL` can select it at launch.

The agent can list, search, and read notes in the open folders and OKFGraph. It does not overwrite
or delete existing documents. **Allow new notes** adds tools that can create new files or database
notes for that run. **Save to Library** stores the current report in the OKFGraph Inbox. Attachments
are text-only and bounded; the pane shows whether excerpts go to OpenAI or the configured Ollama
endpoint. Prompts, recent conversation, attached text, and the excerpts returned by CalmMD tools
are sent to the selected provider. The agent accesses CalmMD and OKFGraph in-process through their
Rust APIs; it does not route its own tools through the MCP server. See the
[research-agent integration plan](docs/RESEARCH-AGENT-INTEGRATION-PLAN.md).

In the GPUI sidebar, **Filesystem** lists configured source folders and supported
document formats. Select a file or folder and choose **Ingest**, or use its right-click
menu. Folder ingestion includes supported files in subfolders. **Database** opens
the stored notes in a virtual tree and keeps the source folder hierarchy under
**Imports**. The database owns edits to those notes. A sync folder is optional and
is not needed for ingestion, editing, or searching the database. Re-ingest a source
explicitly to bring in changes. CalmMD reports conflicts when both copies change.

Markdown and UTF-8 text ingest directly. PDF and Office formats require OKFGraph's
Bobine add-on. On Windows, set `CALMMD_OKFGRAPH_PDF_PLUGIN` to the compatible
`okfgraph_pdf.dll` when building to copy it beside the executable. The native loader
also accepts the runtime environment variable `OKFGRAPH_PDF_PLUGIN`.
On Windows, feature builds bundle the OpenSSL 3 runtime DLLs beside the executable when
`OPENSSL_DIR`, `OPENSSL_LIB_DIR`, or the vcpkg environment points to the OpenSSL installation.
OKFGraph builds also bundle ONNX Runtime 1.31.x from the Python environment selected by
`CALMMD_OKFGRAPH_VENV` (or `VIRTUAL_ENV`). For example, in PowerShell set
`$env:CALMMD_OKFGRAPH_VENV='D:\User\Documents\Python\OKFgraph\.venv'` and
`$env:CALMMD_RESEARCH_AGENT='1'` before `npm run app:package`. The packaged executable selects that
runtime through Embroider before opening the library. The package includes the CPU runtime DLLs and
their notices; CUDA acceleration still needs its provider and CUDA dependencies available on the
machine.

### Sample workspace

In the GPUI app, **File → Startup Folder** sets the folder CalmMD opens when there is no session
to restore and you launch without a file or folder. The first-launch setup offers a
`CalmMD` folder in your system Documents folder. It can also copy the sample notes into the
folder you choose.

Open [the sample workspace](docs/samples/workspace) with **File → Open Folder** and start with
[`00-Start-Here.md`](docs/samples/workspace/00-Start-Here.md). It has 15 editable notes with tasks,
tables, code, math, Mermaid diagrams, and nested folders for trying bookmarks and file moves.

### PDF export

PDFs are laid out by the local [Takumi](https://takumi.kane.tw) engine: native Rust in the desktop
app and a local WASM build in the browser demo. No browser print process, TeX installation or network
service is needed. The older [Paged.js](https://pagedjs.org)/Chromium path remains available only in
the legacy Tauri comparison build. Put
`---pagebreak---` on its own line for a manual page break. See [`docs/samples`](docs/samples) for
example output.

### Your own themes

Open **View → Document Style → Open Themes Folder…** and drop in a `.css` file. A comment at the top
names it and picks the built-in style it starts from:

```css
/* @name Sepia
   @base paper */
:root { --preview-bg: #f5ecdc; }
.md-body { --fg: #46382a; --link: #9a4d12; }
```

Themes apply to the preview, Live mode and every export.

### Keyboard

`Ctrl` on Windows and Linux, `⌘` on macOS. **Help → Keyboard Shortcuts** (`F1`) lists them all.

| Action | Shortcut | Action | Shortcut |
|---|---|---|---|
| Command palette | `Mod+Shift+P` | Go to file | `Mod+P` |
| Cycle view mode | `Mod+E` | Sidebar | `Mod+\` |
| Bold / Italic / Link | `Mod+B` / `Mod+I` / `Mod+K` | Heading 1–6 | `Mod+Shift+1…6` |
| Toggle task | `Mod+Enter` | Switch Space | `Mod+Alt+O` |
| Highlight | `Mod+Shift+M` | All shortcuts | `F1` |

## Download

Get the latest version for your system from [Releases](../../releases/latest), or from the
[website](https://amilcarmalave.github.io/CalmMD/), which picks the right file for you.

| System | Files |
|---|---|
| **Windows** 10 and 11 | `.exe` installer (no admin rights needed) or `.msi`, for x64 and ARM |
| **macOS** | `.dmg` for Apple silicon and Intel |
| **Linux** | `.AppImage`, `.deb` or `.rpm` |

The installers aren't signed with a paid certificate yet, so the first launch shows a warning:

- **Windows:** "Windows protected your PC" → **More info** → **Run anyway**.
- **macOS:** CalmMD isn't notarized by Apple yet, so macOS says it "could not verify CalmMD is free of
  malware". Click **Done** (not Move to Trash), then open **System Settings → Privacy & Security**, scroll
  down to "CalmMD was blocked" and click **Open Anyway**. You only do this once. Or install from the
  terminal, which avoids the warning: `curl -fsSL https://amilcarmalave.github.io/CalmMD/install.sh | sh`. On Windows, the same
  from Command Prompt or PowerShell: `powershell -NoProfile -Command "irm https://amilcarmalave.github.io/CalmMD/install.ps1 | iex"`

## Building from source

You need [Node.js](https://nodejs.org) 20+ and [Rust](https://rustup.rs) 1.95+ (stable). GPUI Kit
also needs MSVC on Windows and a working Vulkan driver on Linux. See
[`docs/PACKAGING.md`](docs/PACKAGING.md) for per-platform prerequisites and artifact details.

```sh
npm install
npm run app:dev       # the GPUI Kit desktop app
npm run app:build     # release binary in target/release
npm run app:package   # ZIP / .app / .deb and tarball in dist/
```

For one compatibility release the old webview shell is still available as
`npm run app:dev:legacy` and `npm run app:build:legacy`. It is not used by default CI artifacts.

`npm run dev` runs the legacy Solid/CodeMirror editor in a browser (no Rust needed) against an
in-memory file system. Add `?demo` to the URL for a showcase document.

The default desktop app is `apps/calmmd-gpui`. It shares `crates/calmmd-core` with the MCP server and
includes a native Markdown editor, preview, search, light/dark themes and direct Rust export. See
[`docs/RUST-CORE-PLAN.md`](docs/RUST-CORE-PLAN.md#11-gpui-kit-shell-migration-active-plan) for the
migration history and remaining manual cutover checks.

## Privacy

CalmMD has no telemetry and no account, and it works fully offline. The one thing it can ask the
internet is whether there's a new version: the first time it opens, it asks whether you'd like that,
and if you say yes it checks GitHub's latest release about once a day (Help menu to turn it off). Remote images in your documents load like they would in a browser, and video embeds stay
inert until you click them, then use YouTube's privacy-enhanced domain.

## Contributing

Bug reports, ideas and pull requests are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md). How the code fits
together is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), and product decisions are in [SPEC.md](SPEC.md).

If CalmMD is useful to you, the best way to help is to **star the repository** and tell a friend.

## License

[MIT](LICENSE) © CalmMD contributors. Third-party components are listed in
[THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
