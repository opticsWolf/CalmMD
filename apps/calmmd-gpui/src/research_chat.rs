//! Saved Research chats: scope keys, app metadata, run admission and views of
//! Rig's committed conversation.
//!
//! Rig's log is the authority for conversation entries. The manifest beside it
//! is app metadata with its own version: titles, lineage, model selection,
//! attempts and usage. A broken manifest or log is reported instead of being
//! rewritten, so a user can recover what is still on disk.

use crate::research_agent::CompactionSummary;
use base64::Engine as _;
use calmmd_core::AppContext;
use fs2::FileExt as _;
use rig_core::{
    completion::Message,
    conversation::{Change, Conversation, MessageId},
    message::{AssistantContent, DocumentSourceKind, UserContent},
};
use rig_memory::{
    DirStore, Files as _, LogRecord, Store as _, Writer, history, load, summary_author, summary_state,
    summarized_in_log,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    hash::{Hash, Hasher},
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const MANIFEST: &str = "calmmd-chats.json";
const MANIFEST_LOCK: &str = "calmmd-chats.lock";
const INDEX_VERSION: u32 = 1;
const CHAT_PREFIX: &str = "chat-";
const MAX_ATTEMPTS: usize = 8;

/// A stable, filesystem-safe key for the Space (or app-local) scope.
pub(crate) fn scope_key(space_id: Option<&str>) -> String {
    let Some(id) = space_id.filter(|id| !id.trim().is_empty()) else {
        return "app-local".to_owned();
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    format!("space-{:016x}", hasher.finish())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

fn valid_chat_id(id: &str) -> bool {
    id.starts_with(CHAT_PREFIX)
        && rig_memory::check_log_name(id).is_ok()
        && id.len() < rig_memory::MAX_NEW_LOG_NAME
}

/// One submitted draft, kept before dispatch so a failed or restarted run can
/// recover what the user sent. Attachments hold their own content: the source
/// file may move after the attempt.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct StoredAttachment {
    pub name: String,
    pub text: Option<String>,
    pub png: Option<Vec<u8>>,
}

impl StoredAttachment {
    pub(crate) fn size_hint(&self) -> usize {
        self.text.as_ref().map_or(0, String::len)
    }

}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AttemptState {
    #[default]
    Pending,
    Completed,
    Failed,
    Interrupted,
    /// The append may have succeeded before the UI saw the terminal event.
    Unresolved,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AttemptRecord {
    pub id: String,
    pub state: AttemptState,
    pub prompt: String,
    pub attachments: Vec<StoredAttachment>,
    pub partial: String,
    pub started_at: u64,
    pub error: Option<String>,
    pub assistant_id: Option<String>,
    pub expected_prompt: Option<MessageId>,
}

impl AttemptRecord {
    pub(crate) fn new(prompt: String, attachments: Vec<StoredAttachment>) -> Self {
        Self {
            id: format!("attempt-{}", new_chat_id()),
            prompt,
            attachments,
            started_at: now_ms(),
            ..Self::default()
        }
    }

}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ChatMeta {
    pub id: String,
    pub title: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub archived: bool,
    pub parent: Option<String>,
    pub cut_point: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub summary: Option<CompactionSummary>,
    pub attempts: Vec<AttemptRecord>,
    /// Token usage by committed assistant message id, when the provider gave it.
    pub usage: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct Manifest {
    version: u32,
    last_opened: Option<String>,
    chats: BTreeMap<String, ChatMeta>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    deleting: BTreeSet<String>,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            version: INDEX_VERSION,
            last_opened: None,
            chats: BTreeMap::new(),
            deleting: BTreeSet::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ChatSummary {
    pub id: String,
    pub title: String,
    pub preview: String,
    pub updated_at: u64,
    pub model: String,
    pub archived: bool,
    pub branched: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ChatList {
    pub chats: Vec<ChatSummary>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ToolCallView {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ToolResultView {
    pub call: String,
    pub name: String,
    pub text: String,
    pub is_error: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ChatMessage {
    pub id: Option<String>,
    pub role: &'static str,
    pub text: String,
    pub thinking: String,
    pub attachments: Vec<StoredAttachment>,
    pub calls: Vec<ToolCallView>,
    pub results: Vec<ToolResultView>,
    pub compacted: bool,
    pub marker: bool,
    pub partial: bool,
    pub unavailable: bool,
}

impl ChatMessage {
    fn new(id: Option<MessageId>, role: &'static str) -> Self {
        Self {
            id: id.map(|id| id.to_string()),
            role,
            text: String::new(),
            thinking: String::new(),
            attachments: Vec::new(),
            calls: Vec::new(),
            results: Vec::new(),
            compacted: false,
            marker: false,
            partial: false,
            unavailable: false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ChatSnapshot {
    pub meta: ChatMeta,
    pub messages: Vec<ChatMessage>,
    pub summary: CompactionSummary,
    pub compacted_messages: usize,
}

/// Holds an exclusive, cross-process run lease for one chat. The file stays
/// locked until the run task drops it, including when the task is aborted.
pub(crate) struct RunLease {
    _file: File,
}

impl RunLease {
    fn acquire(store: &ChatStorage, chat_id: &str) -> Result<Self, String> {
        if !valid_chat_id(chat_id) {
            return Err("This chat cannot be opened for writing.".to_owned());
        }
        let path = store.dir.join(format!("{chat_id}.runlock"));
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .open(path)
            .map_err(|error| format!("Could not open the chat run lock: {error}"))?;
        file.try_lock_exclusive()
            .map_err(|_| "This chat is already running in another window or app instance.".to_owned())?;
        Ok(Self { _file: file })
    }
}

#[derive(Clone)]
pub(crate) struct ChatStorage {
    store: Arc<DirStore>,
    dir: PathBuf,
}

impl ChatStorage {
    #[cfg(test)]
    pub(crate) fn from_store(store: Arc<DirStore>, dir: PathBuf) -> Self {
        Self { store, dir }
    }

    pub(crate) fn open(context: &AppContext, scope: Option<&str>) -> Result<Self, String> {
        let dir = context
            .data_dir()
            .join("research-chats")
            .join(scope_key(scope));
        let store = DirStore::open(&dir)
            .map_err(|error| format!("Research chat store cannot be opened: {error}"))?;
        Ok(Self {
            store: Arc::new(store),
            dir,
        })
    }

    pub(crate) fn store(&self) -> Arc<DirStore> {
        self.store.clone()
    }

    fn manifest(&self) -> Result<Manifest, String> {
        let bytes = match self.store.read_file(MANIFEST) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Manifest::default())
            }
            Err(error) => return Err(format!("Research chat index is unreadable: {error}")),
        };
        let manifest: Manifest = serde_json::from_slice(&bytes)
            .map_err(|error| format!("Research chat index is unreadable: {error}"))?;
        if manifest.version != INDEX_VERSION {
            return Err(format!(
                "Research chats use an unsupported app metadata version ({}) and were left untouched.",
                manifest.version
            ));
        }
        Ok(manifest)
    }

    fn write_manifest(&self, manifest: &Manifest) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(manifest)
            .map_err(|error| format!("Could not write the research chat index: {error}"))?;
        self.store
            .write_file(MANIFEST, &bytes)
            .map_err(|error| format!("Could not write the research chat index: {error}"))
    }

    fn lock_manifest(&self) -> Result<File, String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|error| format!("Could not create the research chat directory: {error}"))?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join(MANIFEST_LOCK))
            .map_err(|error| format!("Could not open the research chat index lock: {error}"))?;
        fs2::FileExt::lock_exclusive(&file)
            .map_err(|error| format!("Could not lock the research chat index: {error}"))?;
        Ok(file)
    }

    pub(crate) fn list(&self) -> Result<ChatList, String> {
        let manifest = self.manifest()?;
        let mut errors = Vec::new();
        for id in &manifest.deleting {
            if let Err(error) = self.delete(id) {
                errors.push(error);
            }
        }
        let logs = self.store.logs().map_err(|error| {
            format!("Research chat logs cannot be listed: {error}")
        })?;
        let ids: BTreeSet<_> = logs
            .into_iter()
            .chain(
                manifest.chats.values()
                    .filter(|meta| !meta.attempts.is_empty() || meta.parent.is_some())
                    .map(|meta| meta.id.clone()),
            )
            .collect();
        let mut chats = Vec::new();
        for id in ids {
            if !valid_chat_id(&id) || manifest.deleting.contains(&id) {
                continue;
            }
            let meta = manifest.chats.get(&id);
            let meta = match meta {
                Some(meta) => meta,
                None => {
                    if let Err(error) = load(&*self.store, &id) {
                        errors.push(format!("{id}: unreadable chat log: {error}"));
                        continue;
                    }
                    chats.push(ChatSummary {
                        title: rig_memory::title_of(&id),
                        id,
                        preview: String::new(),
                        updated_at: 0,
                        model: String::new(),
                        archived: false,
                        branched: false,
                    });
                    continue;
                }
            };
            chats.push(ChatSummary {
                id,
                title: meta.title.clone(),
                preview: meta.attempts.last().map_or_else(String::new, |attempt| {
                    let text = attempt.prompt.split_whitespace().collect::<Vec<_>>().join(" ");
                    let mut chars = text.chars();
                    let mut preview: String = chars.by_ref().take(80).collect();
                    if chars.next().is_some() {
                        preview.push('…');
                    }
                    preview
                }),
                updated_at: meta.updated_at,
                model: meta.model.clone().unwrap_or_default(),
                archived: meta.archived,
                branched: meta.parent.is_some(),
            });
        }
        chats.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
        Ok(ChatList { chats, errors })
    }

    pub(crate) fn last_opened(&self) -> Option<String> {
        self.manifest()
            .ok()
            .and_then(|manifest| manifest.last_opened)
            .filter(|id| valid_chat_id(id))
    }

    pub(crate) fn set_last_opened(&self, id: Option<&str>) -> Result<(), String> {
        let _lock = self.lock_manifest()?;
        let mut manifest = self.manifest()?;
        if let Some(id) = id {
            if !manifest.chats.contains_key(id) || manifest.deleting.contains(id) {
                return Err("This chat is no longer in the index.".to_owned());
            }
        }
        if manifest.last_opened.as_deref() != id {
            manifest.last_opened = id.filter(|id| valid_chat_id(id)).map(str::to_owned);
            self.write_manifest(&manifest)?;
        }
        Ok(())
    }

    pub(crate) fn meta(&self, id: &str) -> Result<ChatMeta, String> {
        let mut manifest = self.manifest()?;
        manifest.chats.remove(id)
            .filter(|_| !manifest.deleting.contains(id))
            .ok_or_else(|| "This chat is no longer in the index.".to_owned())
    }

    pub(crate) fn create(&self, title: &str) -> Result<String, String> {
        let _lock = self.lock_manifest()?;
        let mut manifest = self.manifest()?;
        let id = new_chat_id();
        let at = now_ms();
        manifest.chats.insert(
            id.clone(),
            ChatMeta {
                id: id.clone(),
                title: title.trim().to_owned(),
                created_at: at,
                updated_at: at,
                ..ChatMeta::default()
            },
        );
        self.write_manifest(&manifest)?;
        Ok(id)
    }

    pub(crate) fn update_meta(&self, id: &str, apply: impl FnOnce(&mut ChatMeta)) -> Result<(), String> {
        let _lock = self.lock_manifest()?;
        let mut manifest = self.manifest()?;
        let Some(meta) = manifest.chats.get_mut(id).filter(|_| !manifest.deleting.contains(id)) else {
            return Err("This chat is no longer in the index.".to_owned());
        };
        apply(meta);
        self.write_manifest(&manifest)
    }

    pub(crate) fn delete(&self, id: &str) -> Result<(), String> {
        let _lease = self.acquire_lease(id)?;
        let _lock = self.lock_manifest()?;
        let mut manifest = self.manifest()?;
        // Record deletion first so a restart can finish removing the log
        // without reopening it as an orphan or restoring a deleted selection.
        if manifest.deleting.insert(id.to_owned()) {
            if manifest.last_opened.as_deref() == Some(id) {
                manifest.last_opened = None;
            }
            self.write_manifest(&manifest)?;
        }
        let path = self.dir.join("logs").join(format!("{id}.jsonl"));
        if let Err(error) = std::fs::remove_file(path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("Could not delete the chat transcript: {error}"));
            }
        }
        // Blobs are shared by logs in the same Space, including forks.
        manifest.chats.remove(id);
        manifest.deleting.remove(id);
        self.write_manifest(&manifest)
    }

    pub(crate) fn record_attempt(
        &self,
        id: &str,
        attempt: AttemptRecord,
    ) -> Result<(), String> {
        if self.meta(id)?.attempts.iter().any(|item| item.state == AttemptState::Pending) {
            self.recover_attempts(id, &mut self.snapshot(id)?)?;
        }
        self.update_meta(id, |meta| {
            meta.updated_at = attempt.started_at;
            meta.attempts.retain(|item| item.state != AttemptState::Completed);
            meta.attempts.push(attempt);
            if meta.attempts.len() > MAX_ATTEMPTS {
                meta.attempts.drain(..meta.attempts.len() - MAX_ATTEMPTS);
            }
        })
    }

    pub(crate) fn mark_attempt_dispatched(
        &self,
        id: &str,
        attempt_id: &str,
        expected_prompt: MessageId,
    ) -> Result<(), String> {
        self.update_meta(id, |meta| {
            if let Some(attempt) = meta.attempts.iter_mut().find(|attempt| attempt.id == attempt_id) {
                attempt.expected_prompt = Some(expected_prompt);
            }
        })
    }

    pub(crate) fn finish_attempt(
        &self,
        id: &str,
        attempt_id: &str,
        state: AttemptState,
        partial: &str,
        error: Option<&str>,
        usage: Option<Value>,
        assistant_id: Option<&str>,
    ) -> Result<(), String> {
        self.update_meta(id, |meta| {
            if let Some(attempt) = meta.attempts.iter_mut().find(|item| item.id == attempt_id) {
                if attempt.started_at == meta.updated_at {
                    meta.updated_at = now_ms();
                }
                attempt.state = state;
                attempt.partial = partial.to_owned();
                attempt.error = error.map(str::to_owned);
                attempt.assistant_id = assistant_id.map(str::to_owned);
            }
            if let (Some(usage), Some(assistant)) = (usage, assistant_id) {
                meta.usage.insert(assistant.to_owned(), usage);
            }
        })
    }

    pub(crate) fn snapshot(&self, id: &str) -> Result<ChatSnapshot, String> {
        let meta = self.meta(id)?;
        let conversation = load(&*self.store, id)
            .map_err(|error| format!("This chat log cannot be read: {error}"))?;
        let removed = summarized_in_log(&*self.store, id)
            .map_err(|error| format!("This chat history cannot be read: {error}"))?;
        let mut messages = Vec::new();
        for entry in conversation.entries() {
            if entry.author == Some(&summary_author()) {
                // Rig removed these entries from the model's context. Show them
                // in their original order so the visible transcript stays whole.
                if let Some(earlier) = removed.get(&entry.id) {
                    for old in earlier {
                        if let Some(mut view) = message_view(old.id, &old.message) {
                            view.compacted = true;
                            messages.push(view);
                        }
                    }
                }
                let mut marker = ChatMessage::new(Some(entry.id), "summary");
                let summary_text = entry.message.rag_text().unwrap_or_default();
                marker.text = rig_memory::SummaryState::read(&summary_text).summary;
                marker.marker = true;
                messages.push(marker);
                continue;
            }
            if let Some(view) = message_view(Some(entry.id), entry.message) {
                messages.push(view);
            }
        }
        let state = summary_state(&conversation);
        Ok(ChatSnapshot {
            meta,
            messages,
            summary: CompactionSummary {
                text: state.summary,
                read_files: state.read_files,
                modified_files: state.modified_files,
            },
            compacted_messages: removed.values().map(Vec::len).sum(),
        })
    }

    pub(crate) fn open_snapshot(&self, id: &str) -> Result<ChatSnapshot, String> {
        let lease = self.acquire_lease(id);
        let mut snapshot = self.snapshot(id)?;
        if let Ok(_lease) = lease {
            self.recover_attempts(id, &mut snapshot)?;
        }
        Ok(snapshot)
    }

    pub(crate) fn committed_answer(
        &self,
        id: &str,
        attempt: &AttemptRecord,
    ) -> Result<Option<String>, String> {
        let expected = match attempt.state {
            AttemptState::Completed => return Ok(attempt.assistant_id.clone()),
            AttemptState::Pending => attempt.expected_prompt,
            _ => None,
        };
        let Some(expected) = expected else { return Ok(None) };
        let records = history(&*self.store, id)
            .map_err(|error| format!("This chat history cannot be read: {error}"))?;
        // Rig commits a successful run in one push. Inspect that append
        // directly, even if later compaction removed it from model context.
        Ok(records.into_iter().rev().find_map(|(_, record)| {
            let LogRecord::Change(record) = record else { return None };
            let Change::Push { entries } = record.change else { return None };
            let prompt = entries.iter().position(|entry| {
                entry.id == Some(expected)
                    && entry.author.is_none()
                    && matches!(entry.message.as_ref(), Message::User { .. })
            })?;
            entries[prompt + 1..]
                .iter()
                .rev()
                .find(|entry| matches!(entry.message.as_ref(), Message::Assistant { .. }))?
                .id
                .map(|id| id.to_string())
        }))
    }

    // The caller holds the chat lease. Resolve old pending attempts before a
    // later run can consume their predicted message IDs.
    fn recover_attempts(&self, id: &str, snapshot: &mut ChatSnapshot) -> Result<(), String> {
        if !snapshot.meta.attempts.iter().any(|item| item.state == AttemptState::Pending) {
            return Ok(());
        }
        let mut attempts = snapshot.meta.attempts.clone();
        for attempt in attempts.iter_mut().filter(|item| item.state == AttemptState::Pending) {
            if let Some(answer) = self.committed_answer(id, attempt)? {
                attempt.assistant_id = Some(answer);
                attempt.state = AttemptState::Completed;
                attempt.partial.clear();
            } else if attempt.expected_prompt.is_none() && !snapshot.messages.is_empty() {
                attempt.state = AttemptState::Unresolved;
            } else {
                attempt.state = AttemptState::Interrupted;
            }
        }
        self.update_meta(id, |meta| {
            for attempt in &mut meta.attempts {
                if attempt.state == AttemptState::Pending {
                    if let Some(recovered) = attempts.iter().find(|item| item.id == attempt.id) {
                        *attempt = recovered.clone();
                    }
                }
            }
            snapshot.meta.attempts = meta.attempts.clone();
        })
    }

    pub(crate) fn fork(
        &self,
        from: &str,
        through: Option<MessageId>,
        title: &str,
    ) -> Result<String, String> {
        let _lease = self.acquire_lease(from)?;
        let source = self.meta(from)?;
        let to = new_chat_id();
        // The UI passes no cut when replaying the first prompt. Rig's None
        // would copy the entire source, so start an empty branch in that case.
        let summary = if let Some(through) = through {
            let (writer, session) = Writer::open(self.store.clone())
                .map_err(|error| format!("The chat store cannot be opened: {error}"))?;
            if session.agent(from).is_none() {
                return Err("The source chat could not be opened for branching.".to_owned());
            }
            writer.start();
            let branch = writer
                .fork_log(from, &to, Some(through))
                .map_err(|error| format!("Could not fork this chat: {error}"))?;
            writer
                .flush()
                .map_err(|error| format!("Could not save the branch: {error}"))?;
            Some(summary_state(&branch.conversation).into())
        } else {
            None
        };
        let _lock = self.lock_manifest()?;
        let mut manifest = self.manifest()?;
        let at = now_ms();
        manifest.chats.insert(
            to.clone(),
            ChatMeta {
                id: to.clone(),
                title: title.trim().to_owned(),
                created_at: at,
                updated_at: at,
                parent: Some(from.to_owned()),
                cut_point: through.map(|id| id.to_string()),
                provider: source.provider,
                model: source.model,
                summary,
                ..ChatMeta::default()
            },
        );
        self.write_manifest(&manifest)?;
        Ok(to)
    }

    pub(crate) fn acquire_lease(&self, id: &str) -> Result<RunLease, String> {
        RunLease::acquire(self, id)
    }

    /// The committed conversation the persisted runner will load. Compaction
    /// reads this exact revision and applies its summary under a revision
    /// check, so another writer cannot lose its change.
    pub(crate) fn conversation(&self, id: &str) -> Result<Conversation, String> {
        load(&*self.store, id)
            .map_err(|error| format!("This chat log cannot be read: {error}"))
    }

    /// Applies a prepared summary to the revision it was prepared from. A
    /// changed log is reported; nothing is appended on a stale write.
    pub(crate) fn apply_compaction(
        &self,
        id: &str,
        expected_revision: u64,
        preparation: &rig_memory::CompactionPreparation,
        state: &rig_memory::SummaryState,
    ) -> Result<usize, String> {
        let (writer, session) = Writer::open(self.store.clone())
            .map_err(|error| format!("The chat store cannot be opened: {error}"))?;
        let Some(agent) = session.agent(id) else {
            return Err("This chat is no longer available for compaction.".to_owned());
        };
        if agent.conversation.revision() != expected_revision {
            return Err("The chat changed while it was being compacted.".to_owned());
        }
        let old = rig_memory::summarized_prefix(&agent.conversation);
        let mut conversation = agent.conversation.clone();
        let replaces = matching_prefix(&conversation, &preparation.replaces)
            .ok_or_else(|| "The chat changed while it was being compacted.".to_owned())?;
        if rig_memory::apply_summary(&mut conversation, &replaces, state).is_none() {
            return Err("The chat changed while it was being compacted.".to_owned());
        }
        let newly = preparation.replaces.len().saturating_sub(old);
        writer.start();
        writer.save(id, &mut conversation);
        writer
            .flush()
            .map_err(|error| format!("Could not save the summary: {error}"))?;
        self.update_meta(id, |meta| {
            meta.summary = Some(state.clone().into());
        })?;
        Ok(newly)
    }

    /// Persists a summary reached by the in-run hook after Rig committed the
    /// run. The leading messages are still the ones the hook summarized; a
    /// different revision writes nothing.
    pub(crate) fn apply_run_summary(
        &self,
        id: &str,
        expected: &Conversation,
        summary: &CompactionSummary,
        summarized: &[Arc<Message>],
    ) -> Result<(), String> {
        let (writer, session) = Writer::open(self.store.clone())
            .map_err(|error| format!("The chat store cannot be opened: {error}"))?;
        let Some(agent) = session.agent(id) else {
            return Err("This chat is no longer available for compaction.".to_owned());
        };
        let mut conversation = agent.conversation.clone();
        if conversation.revision() != expected.revision()
            || (expected.lineage() != rig_core::conversation::Lineage::EMPTY
                && conversation.lineage() != expected.lineage())
        {
            return Err("The compacted context no longer matches this chat.".to_owned());
        }
        if !conversation.entries().zip(expected.entries()).take(summarized.len())
            .all(|(saved, expected)| saved.id == expected.id)
        {
            return Err("The compacted context no longer matches this chat.".to_owned());
        }
        let replaces = matching_prefix(&conversation, summarized)
            .filter(|_| expected.messages().get(..summarized.len()) == Some(summarized))
            .ok_or_else(|| "The compacted context no longer matches this chat.".to_owned())?;
        let state: rig_memory::SummaryState = summary.clone().into();
        if rig_memory::apply_summary(&mut conversation, &replaces, &state).is_none() {
            return Err("The chat changed while its in-run summary was being saved.".to_owned());
        }
        writer.start();
        writer.save(id, &mut conversation);
        writer
            .flush()
            .map_err(|error| format!("Could not save the in-run summary: {error}"))?;
        self.update_meta(id, |meta| meta.summary = Some(summary.clone()))
    }
}

// Rig checks Arc identity within the loaded conversation. A fresh disk read
// has new Arcs, so verify the original content before rebinding that prefix.
fn matching_prefix(conversation: &Conversation, read: &[Arc<Message>]) -> Option<Vec<Arc<Message>>> {
    let saved = conversation.messages().get(..read.len())?;
    (!read.is_empty() && saved == read).then(|| saved.to_vec())
}

impl From<CompactionSummary> for rig_memory::SummaryState {
    fn from(summary: CompactionSummary) -> Self {
        Self {
            summary: summary.text,
            read_files: summary.read_files,
            modified_files: summary.modified_files,
        }
    }
}

impl From<rig_memory::SummaryState> for CompactionSummary {
    fn from(state: rig_memory::SummaryState) -> Self {
        Self {
            text: state.summary,
            read_files: state.read_files,
            modified_files: state.modified_files,
        }
    }
}

fn new_chat_id() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!(
        "{}{}-{:x}-{:x}",
        CHAT_PREFIX,
        now_ms(),
        std::process::id(),
        sequence
    )
}

/// A compact, single-line preview of a stored tool result.
pub(crate) fn summarize_tool_text(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let mut short: String = line.chars().take(160).collect();
    if line.chars().count() > 160 {
        short.push('…');
    }
    short
}

fn message_view(id: Option<MessageId>, message: &Message) -> Option<ChatMessage> {
    match message {
        Message::User { content } => {
            let mut view = ChatMessage::new(id, "user");
            let mut tool_only = true;
            for item in content {
                match item {
                    UserContent::Text(text) => {
                        if let Some((name, content)) = rig_core::conversation::attached_file(&text.text) {
                            view.attachments.push(StoredAttachment {
                                name: name.to_owned(),
                                text: Some(content.to_owned()),
                                png: None,
                            });
                        } else {
                            view.text.push_str(&text.text);
                        }
                        tool_only = false;
                    }
                    UserContent::Image(image) => {
                        let bytes = match &image.data {
                            DocumentSourceKind::Raw(bytes) => Some(bytes.clone()),
                            DocumentSourceKind::Base64(base64) => {
                                base64::engine::general_purpose::STANDARD.decode(base64).ok()
                            }
                            _ => None,
                        };
                        view.unavailable |= bytes.is_none();
                        view.attachments.push(StoredAttachment {
                            name: "Attached image".to_owned(),
                            text: None,
                            png: bytes,
                        });
                        tool_only = false;
                    }
                    UserContent::ToolResult(result) => {
                        view.results.push(ToolResultView {
                            call: result.call.to_string(),
                            name: result.name.to_string(),
                            text: result
                                .content
                                .iter()
                                .map(|item| item.to_text("image"))
                                .collect::<Vec<_>>()
                                .join("\n"),
                            is_error: result.is_error,
                        });
                    }
                    _ => {}
                }
            }
            if tool_only {
                view.role = "tool";
            }
            (!view.text.trim().is_empty()
                || !view.attachments.is_empty()
                || !view.results.is_empty())
            .then_some(view)
        }
        Message::Assistant(turn) => {
            let mut view = ChatMessage::new(id, "assistant");
            for block in &turn.content {
                match block {
                    AssistantContent::Text(text) => view.text.push_str(&text.text),
                    AssistantContent::Reasoning(reasoning) => {
                        if !reasoning.text.is_empty() {
                            if !view.thinking.is_empty() {
                                view.thinking.push_str("\n\n");
                            }
                            view.thinking.push_str(&reasoning.text);
                        }
                    }
                    AssistantContent::ToolCall(call) => {
                        view.calls.push(ToolCallView {
                            id: call.id.to_string(),
                            name: call.function.name.to_string(),
                            arguments: serde_json::to_string(&call.function.arguments)
                                .unwrap_or_default(),
                        });
                    }
                    _ => {}
                }
            }
            (!view.text.trim().is_empty()
                || !view.thinking.is_empty()
                || !view.calls.is_empty())
            .then_some(view)
        }
        Message::System { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig_core::{
        conversation::Conversation,
        message::{AssistantContent, ToolName, ToolResultContent},
    };
    use rig_memory::save;
    use serde_json::json;

    fn storage() -> (tempfile::TempDir, ChatStorage) {
        // ChatStorage::open uses an AppContext; tests build the same directory
        // shape directly so the Rig logs and manifest stay in a temp folder.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_owned();
        let store = Arc::new(DirStore::open(&path).unwrap());
        (dir, ChatStorage { store, dir: path })
    }

    #[test]
    fn scope_keys_are_stable_and_isolated() {
        assert_eq!(scope_key(None), "app-local");
        assert_eq!(scope_key(Some("gpui-1")), scope_key(Some("gpui-1")));
        assert_ne!(scope_key(Some("gpui-1")), scope_key(Some("gpui-2")));
        assert!(scope_key(Some("../../etc/passwd")).starts_with("space-"));
    }

    #[test]
    fn manifest_round_trips_and_keeps_attempts() {
        let (_dir, storage) = storage();
        let id = storage.create("First question").unwrap();
        storage
            .record_attempt(
                &id,
                AttemptRecord {
                    id: "attempt-1".into(),
                    prompt: "What changed?".into(),
                    attachments: vec![StoredAttachment {
                        name: "note.md".into(),
                        text: Some("evidence".into()),
                        png: None,
                    }],
                    ..AttemptRecord::default()
                },
            )
            .unwrap();
        storage.finish_attempt(
            &id,
            "attempt-1",
            AttemptState::Completed,
            "",
            None,
            Some(json!({"input_tokens": 3})),
            Some("m1"),
        ).unwrap();
        let meta = storage.meta(&id).unwrap();
        assert_eq!(meta.title, "First question");
        assert_eq!(meta.attempts[0].state, AttemptState::Completed);
        assert_eq!(meta.usage["m1"]["input_tokens"], 3);
    }

    #[test]
    fn a_chat_is_exclusive_across_windows() {
        let (_dir, storage) = storage();
        let id = storage.create("Exclusive").unwrap();
        let _lease = storage.acquire_lease(&id).unwrap();
        assert!(storage.acquire_lease(&id).is_err());
    }

    #[test]
    fn reopening_recovers_interrupted_drafts_and_recognizes_committed_attempts() {
        let (_dir, storage) = storage();
        let id = storage.create("Recovery").unwrap();
        let lease = storage.acquire_lease(&id).unwrap();
        let attempt = AttemptRecord::new(
            "Recover me".into(),
            vec![StoredAttachment { name: "evidence.md".into(), text: Some("evidence".into()), png: None }],
        );
        storage.record_attempt(&id, attempt.clone()).unwrap();
        let mut conversation = storage.conversation(&id).unwrap();
        let expected = conversation.clone().push(Message::user("Recover me"));
        storage.mark_attempt_dispatched(&id, &attempt.id, expected).unwrap();
        assert_eq!(storage.open_snapshot(&id).unwrap().meta.attempts[0].state, AttemptState::Pending);
        drop(lease);

        let reopened = storage.open_snapshot(&id).unwrap();
        assert!(reopened.messages.is_empty());
        assert_eq!(reopened.meta.attempts[0].state, AttemptState::Interrupted);
        assert_eq!(reopened.meta.attempts[0].attachments[0].text.as_deref(), Some("evidence"));
        storage.finish_attempt(&id, &attempt.id, AttemptState::Interrupted, "Saved partial", None, None, None).unwrap();

        let lease = storage.acquire_lease(&id).unwrap();
        let next = AttemptRecord::new("Retry".into(), Vec::new());
        storage.record_attempt(&id, next.clone()).unwrap();
        storage.mark_attempt_dispatched(&id, &next.id, expected).unwrap();
        conversation.extend([Message::user("Retry"), Message::assistant("Committed")]);
        save(&*storage.store, &id, &mut conversation).unwrap();
        drop(lease);

        let reopened = storage.open_snapshot(&id).unwrap();
        assert_eq!(reopened.messages.len(), 2);
        assert_eq!(reopened.meta.attempts[0].state, AttemptState::Interrupted);
        assert_eq!(reopened.meta.attempts[0].partial, "Saved partial");
        assert_eq!(reopened.meta.attempts[1].state, AttemptState::Completed);
        assert_eq!(reopened.meta.attempts[1].assistant_id, reopened.messages[1].id);
    }

    #[test]
    fn in_run_summary_requires_the_exact_prefix_and_revision() {
        let (_dir, storage) = storage();
        let id = storage.create("Compaction").unwrap();
        let mut conversation = storage.conversation(&id).unwrap();
        conversation.extend([
            Message::user("Original"),
            Message::assistant("Original answer"),
            Message::user("Recent"),
            Message::assistant("Recent answer"),
        ]);
        save(&*storage.store, &id, &mut conversation).unwrap();
        let summary = CompactionSummary { text: "Summary".into(), ..CompactionSummary::default() };
        let original = conversation.messages()[..2].to_vec();
        let different = vec![Arc::new(Message::user("Different")), original[1].clone()];
        assert!(storage.apply_run_summary(&id, &conversation, &summary, &different).is_err());

        let baseline = conversation.clone();
        conversation.extend([Message::user("Additional"), Message::assistant("Additional answer")]);
        save(&*storage.store, &id, &mut conversation).unwrap();
        assert!(storage.apply_run_summary(&id, &baseline, &summary, &original).is_err());
        assert_eq!(storage.conversation(&id).unwrap().messages().len(), 6);

        storage.apply_run_summary(&id, &conversation, &summary, &original).unwrap();
        let snapshot = storage.snapshot(&id).unwrap();
        assert!(snapshot.messages.iter().any(|message| message.compacted && message.text == "Original"));
        assert!(snapshot.messages.iter().any(|message| message.text == "Additional answer"));
    }

    #[test]
    fn fork_copies_only_committed_turns() {
        let (_dir, storage) = storage();
        let id = storage.create("Fork me").unwrap();
        let mut conversation = Conversation::new();
        conversation.push(Message::user("first"));
        let first = conversation.push(Message::assistant("answer"));
        let second = conversation.push(Message::user("second"));
        conversation.push(Message::assistant("second answer"));
        save(&*storage.store, &id, &mut conversation).unwrap();
        let branch = storage.fork(&id, Some(first), "Before second").unwrap();
        let branched = load(&*storage.store, &branch).unwrap();
        assert_eq!(branched.messages().len(), 2);
        assert!(branched.index_of(second).is_none());
        assert_eq!(storage.meta(&branch).unwrap().parent.as_deref(), Some(id.as_str()));
        let before_first = storage.fork(&id, None, "Before first").unwrap();
        let snapshot = storage.snapshot(&before_first).unwrap();
        assert!(snapshot.messages.is_empty());
        assert_eq!(snapshot.meta.parent.as_deref(), Some(id.as_str()));
        assert_eq!(storage.conversation(&id).unwrap().messages().len(), 4);
    }

    #[test]
    fn unreadable_logs_are_reported_without_losing_other_chats() {
        let (_dir, storage) = storage();
        let good = storage.create("Good").unwrap();
        let mut conversation = Conversation::new();
        conversation.push(Message::user("hello"));
        save(&*storage.store, &good, &mut conversation).unwrap();
        let bad = "chat-broken";
        std::fs::create_dir_all(storage.dir.join("logs")).unwrap();
        let broken = b"{\"seq\":0,\"n\":0,\"t\":1,\"type\":\"state\",\"key\":\"x\",\"value\":1}\n";
        std::fs::write(storage.dir.join("logs").join(format!("{bad}.jsonl")), broken).unwrap();
        let list = storage.list().unwrap();
        assert!(list.chats.iter().any(|chat| chat.id == good));
        assert!(list.errors.iter().any(|error| error.contains(bad)));
    }

    #[test]
    fn compaction_refuses_a_stale_revision() {
        use rig_memory::{SummaryState, prepare_compaction};

        let (_dir, storage) = storage();
        let id = storage.create("Stale").unwrap();
        let mut conversation = Conversation::new();
        for index in 0..4 {
            conversation.push(Message::user(format!("message {index}")));
            conversation.push(Message::assistant(format!("answer {index}")));
        }
        save(&*storage.store, &id, &mut conversation).unwrap();
        let expected = conversation.revision();
        let preparation = prepare_compaction(&conversation, 1, false).expect("a cut point");
        let state = SummaryState {
            summary: "Earlier work".to_owned(),
            ..SummaryState::default()
        };
        let mut other = load(&*storage.store, &id).unwrap();
        other.push(Message::user("a later writer"));
        save(&*storage.store, &id, &mut other).unwrap();
        assert!(storage
            .apply_compaction(&id, expected, &preparation, &state)
            .is_err());
        assert_eq!(load(&*storage.store, &id).unwrap().messages().len(), 9);
        let fresh = storage.conversation(&id).unwrap();
        let preparation = prepare_compaction(&fresh, 1, false).expect("a cut point");
        assert!(storage.apply_compaction(&id, fresh.revision(), &preparation, &state).unwrap() > 0);
    }

    #[test]
    fn archive_and_last_opened_survive_a_reopen() {
        let (_dir, storage) = storage();
        let id = storage.create("Archived").unwrap();
        let mut conversation = Conversation::new();
        conversation.push(Message::user("hello"));
        save(&*storage.store, &id, &mut conversation).unwrap();
        storage
            .update_meta(&id, |meta| meta.archived = true)
            .unwrap();
        storage.set_last_opened(Some(&id)).unwrap();
        let reopened = ChatStorage::from_store(storage.store.clone(), storage.dir.clone());
        assert_eq!(reopened.last_opened().as_deref(), Some(id.as_str()));
        let list = reopened.list().unwrap();
        assert!(list.chats.iter().any(|chat| chat.id == id && chat.archived));
    }

    #[test]
    fn deleting_a_chat_removes_its_log_and_preserves_its_fork() {
        let (_dir, storage) = storage();
        let id = storage.create("Original").unwrap();
        let mut conversation = Conversation::new();
        conversation.push(Message::user("Hello"));
        let answer = conversation.push(Message::assistant("Hi"));
        save(&*storage.store, &id, &mut conversation).unwrap();
        let fork = storage.fork(&id, Some(answer), "Fork").unwrap();
        storage.set_last_opened(Some(&id)).unwrap();

        let lease = storage.acquire_lease(&id).unwrap();
        assert!(storage.delete(&id).is_err());
        drop(lease);
        storage.delete(&id).unwrap();

        assert!(storage.meta(&id).is_err());
        assert!(!storage.store.logs().unwrap().contains(&id));
        assert!(storage.last_opened().is_none());
        assert!(storage.set_last_opened(Some(&id)).is_err());
        assert_eq!(storage.snapshot(&fork).unwrap().messages.len(), 2);
        storage.delete(&id).unwrap();
    }

    #[test]
    fn a_missing_attachment_blob_is_reported_not_lost() {
        let (_dir, storage) = storage();
        let id = storage.create("Missing image").unwrap();
        let mut conversation = Conversation::new();
        conversation.push(Message::User {
            content: vec![UserContent::image_raw(
                vec![137, 80, 78, 71, 13, 10, 26, 10],
                Some(rig_core::message::ImageMediaType::PNG),
                Some(rig_core::message::ImageDetail::Auto),
            )],
        });
        save(&*storage.store, &id, &mut conversation).unwrap();
        let blobs: Vec<String> = storage
            .store
            .files()
            .unwrap()
            .into_iter()
            .filter(|name| name.starts_with("blobs/"))
            .collect();
        assert!(!blobs.is_empty());
        for blob in blobs {
            storage.store.remove_file(&blob).unwrap();
        }
        let snapshot = storage.snapshot(&id).unwrap();
        assert!(snapshot.messages.iter().any(|message| message.unavailable));
    }

    #[test]
    fn tool_results_and_compacted_entries_are_visible() {
        use rig_memory::{SummaryState, apply_summary, prepare_compaction};

        let (_dir, storage) = storage();
        let id = storage.create("Tools").unwrap();
        let mut conversation = Conversation::new();
        conversation.push(Message::user("find the note"));
        let call = AssistantContent::tool_call(
            "call-1",
            ToolName::new("okfgraph_search_notes").unwrap(),
            json!({"query": "note"}),
        );
        let tool_call = call.as_tool_call().unwrap().clone();
        conversation.push(Message::Assistant(
            rig_core::message::AssistantMessage::new(vec![call]),
        ));
        conversation.push(Message::User {
            content: vec![UserContent::tool_result(
                tool_call.id.clone(),
                tool_call.function.name.clone(),
                vec![ToolResultContent::text("found 1 note")],
            )],
        });
        conversation.push(Message::assistant("Here is the note."));
        save(&*storage.store, &id, &mut conversation).unwrap();

        let snapshot = storage.snapshot(&id).unwrap();
        assert!(snapshot.messages.iter().any(|message| message.role == "assistant"
            && message.calls.iter().any(|call| call.name == "okfgraph_search_notes")));
        assert!(snapshot.messages.iter().any(|message| message.role == "tool"
            && message.results.iter().any(|result| result.text.contains("found 1 note"))));

        let mut compacting = load(&*storage.store, &id).unwrap();
        let preparation = prepare_compaction(&compacting, 1, false).unwrap();
        let removed = preparation.replaces.len();
        apply_summary(
            &mut compacting,
            &preparation.replaces,
            &SummaryState { summary: "Earlier work".into(), ..SummaryState::default() },
        ).unwrap();
        let (writer, _session) = Writer::open(storage.store.clone()).unwrap();
        writer.start();
        writer.save(&id, &mut compacting);
        writer.flush().unwrap();
        let snapshot = storage.snapshot(&id).unwrap();
        assert!(removed > 0);
        assert!(snapshot.messages.iter().any(|message| message.marker));
        assert!(snapshot.messages.iter().any(|message| message.compacted));
    }
}
