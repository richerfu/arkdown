use std::collections::HashMap;
use std::path::PathBuf;

use arkdown_watcher::{
    WatchEvent, WatchEventCoalescer, WatchEventKind, WatchFingerprintTracker, WatchInput,
    WatchInvalidationBatch, WatchPathNormalizer,
};
use notify::event::{
    AccessKind, CreateKind, DataChange, MetadataKind, ModifyKind, RemoveKind, RenameMode,
};
use notify::{Event, EventKind};

fn notify_event(kind: EventKind, paths: Vec<PathBuf>) -> Event {
    let mut event = Event::new(kind);
    for path in paths {
        event = event.add_path(path);
    }
    event
}

#[test]
fn macos_fsevents_atomic_replace_coalesces_to_single_target_modification() {
    let target = PathBuf::from("/project/entry/src/main/ets/pages/Index.ets");
    let temp = PathBuf::from("/project/entry/src/main/ets/pages/.!1234!Index.ets");
    let input = WatchInput::new();
    let mut coalescer = WatchEventCoalescer::new().with_known_files([target.clone()]);

    coalescer.record_notify_event(
        &notify_event(EventKind::Create(CreateKind::File), vec![temp.clone()]),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Data(DataChange::Content)),
            vec![temp.clone()],
        ),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
            vec![temp.clone()],
        ),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
            vec![target.clone()],
        ),
        &input,
    );

    let events = coalescer.flush_with(|path| path == target);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].path, target);
    assert_eq!(events[0].kind, WatchEventKind::Modified);
}

#[test]
fn macos_fsevents_atomic_replace_without_temp_create_still_drops_vanished_temp() {
    let target = PathBuf::from("/project/entry/src/main/ets/pages/Index.ets");
    let temp = PathBuf::from("/project/entry/src/main/ets/pages/.!1234!Index.ets");
    let input = WatchInput::new();
    let mut coalescer = WatchEventCoalescer::new().with_known_files([target.clone()]);

    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
            vec![temp.clone()],
        ),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(EventKind::Create(CreateKind::File), vec![target.clone()]),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
            vec![target.clone()],
        ),
        &input,
    );

    let events = coalescer.flush_with(|path| path == target);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].path, target);
    assert_eq!(events[0].kind, WatchEventKind::Modified);
}

#[test]
fn linux_inotify_atomic_replace_coalesces_to_single_target_modification() {
    let target = PathBuf::from("/project/entry/src/main/ets/pages/Index.ets");
    let temp = PathBuf::from("/project/entry/src/main/ets/pages/.!1234!Index.ets");
    let input = WatchInput::new();
    let mut coalescer = WatchEventCoalescer::new().with_known_files([target.clone()]);

    coalescer.record_notify_event(
        &notify_event(EventKind::Create(CreateKind::File), vec![temp.clone()]),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Data(DataChange::Any)),
            vec![temp.clone()],
        ),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::From)),
            vec![temp.clone()],
        ),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::To)),
            vec![target.clone()],
        ),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            vec![temp.clone(), target.clone()],
        ),
        &input,
    );

    let events = coalescer.flush_with(|path| path == target);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].path, target);
    assert_eq!(events[0].kind, WatchEventKind::Modified);
}

#[test]
fn windows_rdcw_atomic_replace_coalesces_to_single_target_modification() {
    let target = PathBuf::from("/project/entry/src/main/ets/pages/Index.ets");
    let temp = PathBuf::from("/project/entry/src/main/ets/pages/.!1234!Index.ets");
    let input = WatchInput::new();
    let mut coalescer = WatchEventCoalescer::new().with_known_files([target.clone()]);

    coalescer.record_notify_event(
        &notify_event(EventKind::Create(CreateKind::Any), vec![temp.clone()]),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(EventKind::Modify(ModifyKind::Any), vec![temp.clone()]),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(EventKind::Remove(RemoveKind::Any), vec![target.clone()]),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::From)),
            vec![temp.clone()],
        ),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::To)),
            vec![target.clone()],
        ),
        &input,
    );

    let events = coalescer.flush_with(|path| path == target);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].path, target);
    assert_eq!(events[0].kind, WatchEventKind::Modified);
}

#[test]
fn non_ets_temp_file_renamed_onto_existing_ets_emits_only_modified_target() {
    let target = PathBuf::from("/project/entry/src/main/ets/pages/Index.ets");
    let temp = PathBuf::from("/project/entry/src/main/ets/pages/Index.ets___jb_tmp___");
    let input = WatchInput::new().with_extensions(vec!["ets".to_string()]);
    let mut coalescer = WatchEventCoalescer::new().with_known_files([target.clone()]);

    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            vec![temp, target.clone()],
        ),
        &input,
    );

    let events = coalescer.flush_with(|path| path == target);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].path, target);
    assert_eq!(events[0].kind, WatchEventKind::Modified);
}

#[test]
fn same_batch_ephemeral_create_and_remove_cancels_completely() {
    let temp = PathBuf::from("/project/entry/src/main/ets/pages/.4913.ets");
    let input = WatchInput::new();
    let mut coalescer = WatchEventCoalescer::new();

    coalescer.record_notify_event(
        &notify_event(EventKind::Create(CreateKind::File), vec![temp.clone()]),
        &input,
    );
    coalescer.record_notify_event(
        &notify_event(EventKind::Remove(RemoveKind::File), vec![temp]),
        &input,
    );

    assert!(coalescer.flush_with(|_| false).is_empty());
}

#[test]
fn genuine_deletion_of_known_source_emits_deleted_across_backends() {
    let helper = PathBuf::from("/project/entry/src/main/ets/pages/Helper.ets");
    let input = WatchInput::new();

    for kind in [
        EventKind::Remove(RemoveKind::File),
        EventKind::Modify(ModifyKind::Name(RenameMode::From)),
        EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
    ] {
        let mut coalescer = WatchEventCoalescer::new().with_known_files([helper.clone()]);
        coalescer.record_notify_event(&notify_event(kind, vec![helper.clone()]), &input);
        let events = coalescer.flush_with(|_| false);
        assert_eq!(events.len(), 1, "expected Deleted for {kind:?}");
        assert_eq!(events[0].path, helper);
        assert_eq!(events[0].kind, WatchEventKind::Deleted);
    }
}

#[test]
fn genuine_rename_of_known_source_emits_deleted_old_and_created_new() {
    let old = PathBuf::from("/project/entry/src/main/ets/pages/Old.ets");
    let new = PathBuf::from("/project/entry/src/main/ets/pages/New.ets");
    let input = WatchInput::new();
    let mut coalescer = WatchEventCoalescer::new().with_known_files([old.clone()]);

    coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            vec![old.clone(), new.clone()],
        ),
        &input,
    );

    let events = coalescer.flush_with(|path| path == new);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].path, old);
    assert_eq!(events[0].kind, WatchEventKind::Deleted);
    assert_eq!(events[1].path, new);
    assert_eq!(events[1].kind, WatchEventKind::Created);
}

#[test]
fn metadata_access_and_folder_events_are_ignored() {
    let target = PathBuf::from("/project/entry/src/main/ets/pages/Index.ets");
    let folder = PathBuf::from("/project/entry/src/main/ets/pages/nested.ets");
    let input = WatchInput::new();
    let mut coalescer = WatchEventCoalescer::new().with_known_files([target.clone()]);

    assert!(!coalescer.record_notify_event(
        &notify_event(
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)),
            vec![target.clone()],
        ),
        &input,
    ));
    assert!(!coalescer.record_notify_event(
        &notify_event(EventKind::Access(AccessKind::Any), vec![target]),
        &input,
    ));
    assert!(!coalescer.record_notify_event(
        &notify_event(EventKind::Create(CreateKind::Folder), vec![folder]),
        &input,
    ));
    assert!(!coalescer.has_pending());
}

#[test]
fn fingerprint_tracker_suppresses_identical_writes_tracks_reverts_and_allows_deletes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let file = temp.path().join("Index.ets");
    std::fs::write(&file, "const v = 1;\n").expect("write v1");
    let canonical = WatchPathNormalizer::normalize(&file);

    let mut baseline = HashMap::new();
    baseline.insert(canonical.clone(), arkdown_core::fnv1a64(b"const v = 1;\n"));
    let mut tracker = WatchFingerprintTracker::from_baseline(baseline);

    // Content-identical rewrite is suppressed.
    let same = WatchInvalidationBatch::from_watch_events_with_tracker(
        &[WatchEvent::new(canonical.clone(), WatchEventKind::Modified)],
        &mut tracker,
    );
    assert!(same.is_empty());

    // Edit v1 -> v2 triggers invalidation and updates baseline.
    std::fs::write(&file, "const v = 2;\n").expect("write v2");
    let edited = WatchInvalidationBatch::from_watch_events_with_tracker(
        &[WatchEvent::new(canonical.clone(), WatchEventKind::Modified)],
        &mut tracker,
    );
    assert_eq!(edited.changed_files, vec![canonical.clone()]);

    // Reverting v2 -> v1 must still trigger invalidation (not stale against v1).
    std::fs::write(&file, "const v = 1;\n").expect("revert v1");
    let reverted = WatchInvalidationBatch::from_watch_events_with_tracker(
        &[WatchEvent::new(canonical.clone(), WatchEventKind::Modified)],
        &mut tracker,
    );
    assert_eq!(reverted.changed_files, vec![canonical.clone()]);

    // Deleting clears the baseline so restoring v1 triggers invalidation.
    std::fs::remove_file(&file).expect("delete file");
    let deleted = WatchInvalidationBatch::from_watch_events_with_tracker(
        &[WatchEvent::new(canonical.clone(), WatchEventKind::Deleted)],
        &mut tracker,
    );
    assert_eq!(deleted.changed_files, vec![canonical.clone()]);

    std::fs::write(&file, "const v = 1;\n").expect("restore v1");
    let restored = WatchInvalidationBatch::from_watch_events_with_tracker(
        &[WatchEvent::new(canonical.clone(), WatchEventKind::Created)],
        &mut tracker,
    );
    assert_eq!(restored.changed_files, vec![canonical]);
}

#[test]
fn invalidation_batch_retain_events_keeps_all_views_in_lockstep() {
    let keep = PathBuf::from("/project/entry/src/main/ets/pages/Index.ets");
    let drop = PathBuf::from("/project/entry/src/main/ets/pages/.!1234!Index.ets");
    let mut batch = WatchInvalidationBatch::from_watch_events(
        &[
            WatchEvent::new(drop, WatchEventKind::Created),
            WatchEvent::new(keep.clone(), WatchEventKind::Modified),
        ],
        &HashMap::new(),
    );
    batch.retain_events(|raw, _| raw.path == keep);
    assert_eq!(batch.events.len(), 1);
    assert_eq!(batch.raw_events.len(), 1);
    assert_eq!(batch.raw_events[0].path, keep);
    assert_eq!(batch.changed_files, vec![keep]);
}

#[cfg(unix)]
#[test]
fn path_normalizer_matches_existing_and_deleted_paths_across_symlinked_root() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().expect("tempdir");
    let real_root = temp.path().join("real");
    let pages = real_root.join("entry/src/main/ets/pages");
    std::fs::create_dir_all(&pages).expect("create pages");
    let link_root = temp.path().join("alias");
    symlink(&real_root, &link_root).expect("symlink root");

    let real_file = pages.join("Deleted.ets");
    let alias_file = link_root.join("entry/src/main/ets/pages/Deleted.ets");
    std::fs::write(&real_file, "export const x = 1;").expect("write file");
    let while_present = WatchPathNormalizer::normalize(&alias_file);
    assert_eq!(while_present, WatchPathNormalizer::normalize(&real_file));

    std::fs::remove_file(&real_file).expect("remove file");
    let after_delete = WatchPathNormalizer::normalize(&alias_file);
    assert_eq!(after_delete, while_present);
}
