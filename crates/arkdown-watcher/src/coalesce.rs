//! Cross-platform filesystem watcher event normalization and batch coalescing.
//!
//! Translates raw `notify` events across macOS (FSEvents/kqueue), Linux
//! (inotify), and Windows (`ReadDirectoryChangesW`) into deterministic,
//! coalesced [`WatchEvent`] batches.
//!
//! Upstream alignment: Rollup's `FileWatcher` / `Watcher::invalidate`
//! (`eventsRewrites` in `rollup-lite/dist/shared/watch.js`), which cancels
//! same-batch `create -> delete` sequences and folds `delete -> create` into
//! `update`.

use std::path::{Path, PathBuf};

use arkdown_path::AbsPath;
use notify::event::{CreateKind, ModifyKind, RemoveKind, RenameMode};
use notify::{Event, EventKind};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::watcher::{WatchEvent, WatchEventKind, WatchInput};

/// Normalizes watcher paths to a canonical filesystem identity while remaining
/// lossless for deleted or vanished paths.
pub struct WatchPathNormalizer;

impl WatchPathNormalizer {
    /// Normalize `path` to match startup `SourceStore` and Rolldown identities.
    pub fn normalize(path: &Path) -> PathBuf {
        AbsPath::canonicalize_or_existing_ancestor(path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawPathTransition {
    Created,
    Modified,
    Deleted,
    RenamedTo,
    RenamedAny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoalescedTransition {
    Created,
    Modified,
    Deleted,
    Cancelled,
}

#[derive(Debug, Clone, Copy, Default)]
struct PathBatchState {
    state: Option<CoalescedTransition>,
    saw_created_in_batch: bool,
    saw_renamed_to: bool,
    saw_rename_any: bool,
}

/// Stateful per-session coalescer that folds raw `notify` events within each
/// debounce window and reconciles rename/delete ambiguity against disk state.
pub struct WatchEventCoalescer {
    known_files: FxHashSet<PathBuf>,
    has_known_baseline: bool,
    prune_unknown_deletions: bool,
    pending_order: Vec<PathBuf>,
    pending: FxHashMap<PathBuf, PathBatchState>,
}

impl WatchEventCoalescer {
    /// Construct a coalescer seeded from [`WatchInput::known_files`] and
    /// [`WatchInput::fingerprint_baseline`].
    pub fn from_watch_input(input: &WatchInput) -> Self {
        let mut known_files = FxHashSet::default();
        for path in input
            .known_files
            .iter()
            .chain(input.fingerprint_baseline.keys())
            .chain(input.watch_files.iter())
        {
            known_files.insert(WatchPathNormalizer::normalize(path));
        }
        let has_known_baseline = !known_files.is_empty();
        Self {
            known_files,
            has_known_baseline,
            prune_unknown_deletions: input.prune_unknown_deletions,
            pending_order: Vec::new(),
            pending: FxHashMap::default(),
        }
    }

    /// Construct an empty coalescer without a seeded baseline.
    pub fn new() -> Self {
        Self {
            known_files: FxHashSet::default(),
            has_known_baseline: false,
            prune_unknown_deletions: false,
            pending_order: Vec::new(),
            pending: FxHashMap::default(),
        }
    }

    /// Seed the known-existing file set used to distinguish overwrites/renames
    /// onto existing files from genuinely new files and ephemeral vanished
    /// temporary files.
    pub fn with_known_files<I>(mut self, files: I) -> Self
    where
        I: IntoIterator<Item = PathBuf>,
    {
        for path in files {
            self.known_files
                .insert(WatchPathNormalizer::normalize(&path));
        }
        self.has_known_baseline = true;
        self.prune_unknown_deletions = true;
        self
    }

    /// Return whether any actionable path transitions are buffered for the
    /// current debounce window.
    pub fn has_pending(&self) -> bool {
        !self.pending_order.is_empty()
    }

    /// Record one raw `notify` event into the current debounce batch.
    ///
    /// Returns `true` when at least one actionable path transition was recorded.
    pub fn record_notify_event(&mut self, event: &Event, input: &WatchInput) -> bool {
        match event.kind {
            EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder) => false,
            EventKind::Create(_) => {
                self.record_paths(&event.paths, input, RawPathTransition::Created, true)
            }
            EventKind::Remove(_) => {
                self.record_paths(&event.paths, input, RawPathTransition::Deleted, false)
            }
            EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any) => {
                self.record_paths(&event.paths, input, RawPathTransition::Modified, true)
            }
            EventKind::Modify(ModifyKind::Name(RenameMode::From)) => {
                self.record_paths(&event.paths, input, RawPathTransition::Deleted, false)
            }
            EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
                self.record_paths(&event.paths, input, RawPathTransition::RenamedTo, true)
            }
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
                let mut recorded = false;
                if let Some(from) = event.paths.first() {
                    if input.accepts_extension(from) {
                        self.record_transition(from, RawPathTransition::Deleted);
                        recorded = true;
                    }
                }
                if let Some(to) = event.paths.get(1) {
                    if input.accepts_extension(to) && !to.is_dir() {
                        self.record_transition(to, RawPathTransition::RenamedTo);
                        recorded = true;
                    }
                }
                recorded
            }
            EventKind::Modify(ModifyKind::Name(RenameMode::Any | RenameMode::Other)) => {
                self.record_paths(&event.paths, input, RawPathTransition::RenamedAny, true)
            }
            EventKind::Modify(ModifyKind::Metadata(_) | ModifyKind::Other)
            | EventKind::Access(_)
            | EventKind::Any
            | EventKind::Other => false,
        }
    }

    /// Flush the current batch, reconciling rename/delete states against real
    /// filesystem presence (`Path::is_file`).
    pub fn flush(&mut self) -> Vec<WatchEvent> {
        self.flush_with(|path| path.is_file())
    }

    /// Flush the current batch using a custom file-existence predicate.
    ///
    /// Exists so cross-platform unit tests can deterministically exercise
    /// macOS FSEvents, Linux inotify, and Windows `ReadDirectoryChangesW`
    /// sequences without OS-specific watcher timing.
    pub fn flush_with<F>(&mut self, mut is_file: F) -> Vec<WatchEvent>
    where
        F: FnMut(&Path) -> bool,
    {
        let order = std::mem::take(&mut self.pending_order);
        let mut pending = std::mem::take(&mut self.pending);
        let mut events = Vec::with_capacity(order.len());

        for path in order {
            let Some(batch_state) = pending.remove(&path) else {
                continue;
            };
            let was_known = self.known_files.contains(&path);
            let exists_on_disk = is_file(&path);

            let resolved_kind = if !exists_on_disk {
                if batch_state.saw_created_in_batch && !was_known {
                    // Created and deleted/renamed away in the same debounce window.
                    None
                } else if matches!(batch_state.state, Some(CoalescedTransition::Cancelled)) {
                    None
                } else if self.prune_unknown_deletions && !was_known {
                    // Never existed before this batch and does not exist now.
                    None
                } else {
                    self.known_files.remove(&path);
                    Some(WatchEventKind::Deleted)
                }
            } else if was_known {
                Some(WatchEventKind::Modified)
            } else if batch_state.saw_created_in_batch || batch_state.saw_renamed_to {
                self.known_files.insert(path.clone());
                Some(WatchEventKind::Created)
            } else if matches!(batch_state.state, Some(CoalescedTransition::Modified)) {
                self.known_files.insert(path.clone());
                Some(WatchEventKind::Modified)
            } else if batch_state.saw_rename_any {
                self.known_files.insert(path.clone());
                if self.has_known_baseline {
                    Some(WatchEventKind::Created)
                } else {
                    Some(WatchEventKind::Modified)
                }
            } else {
                self.known_files.insert(path.clone());
                Some(WatchEventKind::Modified)
            };

            if let Some(kind) = resolved_kind {
                events.push(WatchEvent::new(path, kind));
            }
        }

        events
    }

    fn record_paths(
        &mut self,
        paths: &[PathBuf],
        input: &WatchInput,
        transition: RawPathTransition,
        skip_dirs: bool,
    ) -> bool {
        let mut recorded = false;
        for path in paths {
            if !input.accepts_extension(path) {
                continue;
            }
            if skip_dirs && path.is_dir() {
                continue;
            }
            self.record_transition(path, transition);
            recorded = true;
        }
        recorded
    }

    fn record_transition(&mut self, raw_path: &Path, transition: RawPathTransition) {
        let path = WatchPathNormalizer::normalize(raw_path);
        let was_known = self.known_files.contains(&path);
        let entry = self.pending.entry(path.clone()).or_insert_with(|| {
            self.pending_order.push(path);
            PathBatchState::default()
        });

        match transition {
            RawPathTransition::Created => {
                if !was_known {
                    entry.saw_created_in_batch = true;
                }
                entry.state = match entry.state {
                    None | Some(CoalescedTransition::Cancelled) => Some(if was_known {
                        CoalescedTransition::Modified
                    } else {
                        CoalescedTransition::Created
                    }),
                    Some(CoalescedTransition::Created) => Some(CoalescedTransition::Created),
                    Some(CoalescedTransition::Modified) | Some(CoalescedTransition::Deleted) => {
                        Some(CoalescedTransition::Modified)
                    }
                };
            }
            RawPathTransition::RenamedTo => {
                entry.saw_renamed_to = true;
                if !was_known {
                    entry.saw_created_in_batch = true;
                }
                entry.state = match entry.state {
                    None | Some(CoalescedTransition::Cancelled) => Some(if was_known {
                        CoalescedTransition::Modified
                    } else {
                        CoalescedTransition::Created
                    }),
                    Some(CoalescedTransition::Created) => Some(CoalescedTransition::Created),
                    Some(CoalescedTransition::Modified) | Some(CoalescedTransition::Deleted) => {
                        Some(CoalescedTransition::Modified)
                    }
                };
            }
            RawPathTransition::Modified => {
                entry.state = match entry.state {
                    None | Some(CoalescedTransition::Cancelled) => {
                        Some(CoalescedTransition::Modified)
                    }
                    Some(CoalescedTransition::Created) => Some(CoalescedTransition::Created),
                    Some(CoalescedTransition::Modified) | Some(CoalescedTransition::Deleted) => {
                        Some(CoalescedTransition::Modified)
                    }
                };
            }
            RawPathTransition::Deleted => {
                entry.state = match entry.state {
                    None => Some(CoalescedTransition::Deleted),
                    Some(CoalescedTransition::Created) => Some(CoalescedTransition::Cancelled),
                    Some(CoalescedTransition::Modified) => {
                        if entry.saw_created_in_batch && !was_known {
                            Some(CoalescedTransition::Cancelled)
                        } else {
                            Some(CoalescedTransition::Deleted)
                        }
                    }
                    Some(CoalescedTransition::Deleted) => Some(CoalescedTransition::Deleted),
                    Some(CoalescedTransition::Cancelled) => Some(CoalescedTransition::Cancelled),
                };
            }
            RawPathTransition::RenamedAny => {
                entry.saw_rename_any = true;
            }
        }
    }
}

impl Default for WatchEventCoalescer {
    fn default() -> Self {
        Self::new()
    }
}
