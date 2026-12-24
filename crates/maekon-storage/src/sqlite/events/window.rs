use maekon_core::models::event::{Event, WindowLayoutEvent, WindowLayoutEventType};
use sha2::{Digest, Sha256};

/// V2 keys cover the original window observation, including sub-millisecond
/// changes. Use a fixed encoding so a JSON formatting change cannot fork a
/// retry. Keep app names and window titles out of the key and its log lines.
pub(super) fn id(layout: &WindowLayoutEvent) -> String {
    let mut digest = Sha256::new();
    digest.update(b"maekon-window-event-v2\0");
    digest.update(layout.timestamp.timestamp().to_le_bytes());
    digest.update(layout.timestamp.timestamp_subsec_nanos().to_le_bytes());
    digest.update([match layout.event_type {
        WindowLayoutEventType::Focus => 0,
        WindowLayoutEventType::Resize => 1,
        WindowLayoutEventType::Move => 2,
        WindowLayoutEventType::Maximize => 3,
        WindowLayoutEventType::Minimize => 4,
        WindowLayoutEventType::Restore => 5,
    }]);
    let window = &layout.window;
    for field in [&window.app_name, &window.window_title] {
        digest.update((field.len() as u64).to_le_bytes());
        digest.update(field.as_bytes());
    }
    digest.update(window.position.0.to_le_bytes());
    digest.update(window.position.1.to_le_bytes());
    digest.update(window.size.0.to_le_bytes());
    digest.update(window.size.1.to_le_bytes());
    digest.update(window.screen_ratio.to_le_bytes());
    digest.update([u8::from(window.is_fullscreen)]);
    digest.update(window.z_order.to_le_bytes());
    digest.update(layout.screen_resolution.0.to_le_bytes());
    digest.update(layout.screen_resolution.1.to_le_bytes());
    digest.update(layout.monitor_index.to_le_bytes());
    format!("win_v2_{}", hex::encode(digest.finalize()))
}

/// A legacy key alone is ambiguous. Suppress a retry only if the stored
/// event JSON matches too. Never relabel an old row or its private proof.
pub(super) fn legacy_id(event: &Event) -> Option<String> {
    let Event::Window(layout) = event else {
        return None;
    };
    Some(format!(
        "win_{}_{:?}",
        layout.timestamp.timestamp_millis(),
        layout.event_type
    ))
}

#[cfg(test)]
mod tests {
    use super::super::{storage_event_id, SqliteStorage};
    use maekon_core::models::event::{Event, WindowInfo, WindowLayoutEvent, WindowLayoutEventType};
    use maekon_core::ports::batch_sink::UploadProvenance;
    use maekon_core::ports::storage::StorageService;

    fn focus(app: &str, title: &str) -> WindowLayoutEvent {
        WindowLayoutEvent {
            timestamp: "2026-12-20T03:24:00.123100Z".parse().unwrap(),
            event_type: WindowLayoutEventType::Focus,
            window: WindowInfo {
                app_name: app.into(),
                window_title: title.into(),
                position: (-10, 20),
                size: (1280, 800),
                screen_ratio: 0.5,
                is_fullscreen: false,
                z_order: 1,
            },
            screen_resolution: (1920, 1080),
            monitor_index: 0,
        }
    }

    fn proof(id: &str, event: &Event, marker: u8) -> UploadProvenance {
        UploadProvenance::new(id, event, [marker; 32], true, false).unwrap()
    }

    #[tokio::test]
    async fn single_writes_keep_distinct_focus_changes_and_deduplicate_retries() {
        let db = SqliteStorage::open_in_memory(30).unwrap();
        let first = focus("Editor", "synthetic A");
        let simultaneous = focus("Browser", "synthetic B");
        let mut later = first.clone();
        later.timestamp = "2026-12-20T03:24:00.123900Z".parse().unwrap();
        let mut next_ms = first.clone();
        next_ms.timestamp = "2026-12-20T03:24:00.124100Z".parse().unwrap();
        let events = [first, simultaneous, later, next_ms].map(Event::Window);
        for event in &events {
            db.save_event(event).await.unwrap();
            db.save_event(event).await.unwrap();
        }

        let stored = db
            .get_events(
                "2026-12-20T03:23:59Z".parse().unwrap(),
                "2026-12-20T03:24:01Z".parse().unwrap(),
                10,
            )
            .await
            .unwrap();
        let payloads = |events: &[Event]| {
            let mut json: Vec<_> = events
                .iter()
                .map(|e| serde_json::to_string(e).unwrap())
                .collect();
            json.sort();
            json
        };
        assert_eq!(stored.len(), 4);
        assert_eq!(payloads(&stored), payloads(&events));
    }

    #[tokio::test]
    async fn batch_and_provenance_writes_share_the_key_and_keep_the_first_proof() {
        let db = SqliteStorage::open_in_memory(30).unwrap();
        let a = Event::Window(focus("Editor", "synthetic A"));
        let b = Event::Window(focus("Editor", "synthetic B"));
        let c = Event::Window(focus("Browser", "synthetic A"));
        let [id_a, id_b, id_c] = [&a, &b, &c].map(storage_event_id);
        let proof_a = proof(&id_a, &a, 1);
        let proof_c = proof(&id_c, &c, 3);
        assert!(db
            .save_event_with_upload_provenance(&a, Some(&proof_a))
            .await
            .unwrap());
        assert!(db
            .save_event_with_upload_provenance(&c, Some(&proof_c))
            .await
            .unwrap());
        db.save_events_batch(&[a.clone(), b.clone(), b.clone(), c])
            .unwrap();
        assert_eq!(db.get_pending_events(10).await.unwrap().len(), 3);
        db.save_event(&b).await.unwrap();
        for event in [&a, &b] {
            let retry = proof(&storage_event_id(event), event, 9);
            assert!(!db
                .save_event_with_upload_provenance(event, Some(&retry))
                .await
                .unwrap());
        }
        let rows = db
            .get_pending_events_with_upload_provenance(10)
            .await
            .unwrap();
        assert_eq!(rows.len(), 3);
        for (id, expected) in [(id_a, Some(proof_a)), (id_b, None), (id_c, Some(proof_c))] {
            let row = rows
                .iter()
                .find(|r| r.storage_id.as_ref() == Some(&id))
                .unwrap();
            assert_eq!(storage_event_id(&row.event), id);
            assert_eq!(row.provenance, expected);
        }
    }

    #[tokio::test]
    async fn batch_preserves_simultaneous_windows_across_the_analyze_threshold() {
        let db = SqliteStorage::open_in_memory(30).unwrap();
        let events: Vec<_> = (0..201)
            .map(|i| Event::Window(focus("Editor", &format!("Synthetic window number {i}"))))
            .collect();
        // Seed sqlite_stat1 while events is empty, then observe actual planner statistics.
        db.run_analyze().unwrap();
        let has_stats = || {
            db.conn
                .test_lock()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_stat1 WHERE tbl = 'events')",
                    [],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap()
        };
        assert!(!has_stats());
        assert_eq!(db.save_events_batch(&events[..100]).unwrap(), 100);
        assert_eq!(db.get_pending_events(250).await.unwrap().len(), 100);
        assert!(!has_stats());
        assert_eq!(db.save_events_batch(&events[100..]).unwrap(), 101);
        assert_eq!(db.get_pending_events(250).await.unwrap().len(), 201);
        assert!(has_stats());
    }

    #[tokio::test]
    async fn legacy_retry_preserves_the_row_and_does_not_hide_a_different_window() {
        let db = SqliteStorage::open_in_memory(30).unwrap();
        let first = focus("Editor", "synthetic A");
        let legacy = format!("win_{}_Focus", first.timestamp.timestamp_millis());
        let timestamp = first.timestamp.to_rfc3339();
        let original = Event::Window(first);
        let old_proof = proof(&legacy, &original, 7);
        db.conn
            .test_lock()
            .execute(
                "INSERT INTO events (event_id, event_type, timestamp, data, upload_provenance)
                 VALUES (?1, 'window_Focus', ?2, ?3, ?4)",
                rusqlite::params![
                    legacy,
                    timestamp,
                    serde_json::to_string(&original).unwrap(),
                    serde_json::to_string(&old_proof).unwrap()
                ],
            )
            .unwrap();

        let new_id = storage_event_id(&original);
        assert_ne!(new_id, legacy);
        db.save_event(&original).await.unwrap();
        db.save_events_batch(std::slice::from_ref(&original))
            .unwrap();
        let retry = proof(&new_id, &original, 8);
        assert!(!db
            .save_event_with_upload_provenance(&original, Some(&retry))
            .await
            .unwrap());
        let single = Event::Window(focus("Editor", "synthetic B"));
        let batch = Event::Window(focus("Browser", "synthetic A"));
        db.save_event(&single).await.unwrap();
        db.save_events_batch(std::slice::from_ref(&batch)).unwrap();
        let other = Event::Window(focus("Browser", "synthetic B"));
        let other_id = storage_event_id(&other);
        let other_proof = proof(&other_id, &other, 9);
        assert!(db
            .save_event_with_upload_provenance(&other, Some(&other_proof))
            .await
            .unwrap());

        let rows = db
            .get_pending_events_with_upload_provenance(10)
            .await
            .unwrap();
        assert_eq!(rows.len(), 4);
        let old = rows
            .iter()
            .find(|r| r.storage_id.as_ref() == Some(&legacy))
            .unwrap();
        assert_eq!(old.provenance.as_ref(), Some(&old_proof));
        db.mark_as_sent(&[legacy, storage_event_id(&single), storage_event_id(&batch)])
            .await
            .unwrap();
        db.save_event(&original).await.unwrap();
        let pending = db
            .get_pending_events_with_upload_provenance(10)
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].storage_id.as_ref(), Some(&other_id));
        assert_eq!(pending[0].provenance.as_ref(), Some(&other_proof));
    }

    #[test]
    fn window_identity_is_opaque_stable_and_sensitive_to_full_layout() {
        let layout = focus("PrivateEditor", "ConfidentialDocument");
        let id = |value| storage_event_id(&Event::Window(value));
        let key = id(layout.clone());
        assert_eq!(
            key,
            "win_v2_f73f485f5271a9b75305a0e1aaf0df76cf0ad328dedf98a8d7ebb9cdd6fb42ea"
        );
        assert!(!key.contains("PrivateEditor"));
        assert!(!key.contains("ConfidentialDocument"));
        let encoded = serde_json::to_vec(&layout).unwrap();
        assert_eq!(key, id(serde_json::from_slice(&encoded).unwrap()));
        assert_ne!(id(focus("ab", "c")), id(focus("a", "bc")));
        let distinct = |change: fn(&mut WindowLayoutEvent)| {
            let mut updated = layout.clone();
            change(&mut updated);
            assert_ne!(id(updated), key);
        };
        distinct(|e| e.event_type = WindowLayoutEventType::Resize);
        distinct(|e| e.window.app_name.push('x'));
        distinct(|e| e.window.window_title.push('x'));
        distinct(|e| e.window.position.0 += 1);
        distinct(|e| e.window.position.1 += 1);
        distinct(|e| e.window.size.0 += 1);
        distinct(|e| e.window.size.1 += 1);
        distinct(|e| e.window.screen_ratio = 0.75);
        distinct(|e| e.window.is_fullscreen = true);
        distinct(|e| e.window.z_order += 1);
        distinct(|e| e.screen_resolution.0 += 1);
        distinct(|e| e.screen_resolution.1 += 1);
        distinct(|e| e.monitor_index += 1);
    }
}
