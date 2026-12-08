use std::{sync::mpsc, time::Duration};

use anyhow::Result;
use serde_json::{Value, json};
use tempfile::tempdir;

use super::*;

fn queue() -> Result<Arc<Queue>> {
    Ok(Arc::new(Queue::new(MAX_LINE_BYTES)?))
}

#[test]
fn oversized_unicode_record_keeps_valid_ids_and_complete_json() -> Result<()> {
    let event = json!({
        "timestamp": "2026-12-08T00:00:00Z",
        "level": "INFO",
        "target": "orders",
        "message": "中🦀\u{001B}\"\n".repeat(32_000),
        "trace_id": "b43c62ef303e4778a4b0cb76b88aa52e",
        "span_id": "9927376699df2673",
        "extra": "large".repeat(12_000),
    });
    let line = encode(&event, 4096);
    assert!(line.len() <= 4096);
    assert_eq!(line.last(), Some(&b'\n'));
    let value: Value = serde_json::from_slice(&line)?;
    for key in ["timestamp", "level", "target", "trace_id", "span_id"] {
        assert_eq!(event.get(key), value.get(key));
    }
    assert_eq!(value.get("truncated"), Some(&json!(true)));
    let truncated = value
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(truncated.len() > 1000);
    assert!(
        event
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with(truncated))
    );
    Ok(())
}

#[test]
fn queue_rejects_new_records_at_both_limits_including_the_inflight_record() -> Result<()> {
    for (size, admitted) in [(8, 1024), (64 * 1024, 128)] {
        let queue = queue()?;
        queue.push(vec![0; size]);
        let inflight = queue.next();
        assert!(inflight.is_some());
        for _ in 0..admitted {
            queue.push(vec![1; size]);
        }
        assert_eq!(queue.lock().pending, admitted);
        assert_eq!(queue.lock().bytes, admitted * size);
        assert_eq!(queue.lock().lines.len(), admitted - 1);
        queue.finished(size, false);
        queue.push(vec![2; size]);
        assert_eq!(queue.lock().pending, admitted);
        assert_eq!(queue.lock().lines.back().and_then(|v| v.first()), Some(&2));
    }
    Ok(())
}

#[test]
fn slow_writer_retains_instance_lock_past_deadline() -> Result<()> {
    let tmp = tempdir()?;
    let writer = Storage::open(tmp.path(), "slow", 4096, 8192)?;
    let (release, blocked) = mpsc::channel::<()>();
    let queue = queue()?;
    queue.push(b"{}\n".to_vec());
    let guard = Guard::spawn(queue.clone(), move |_| {
        let _ = blocked.recv();
        drop(writer);
    })?;
    guard.close(Duration::from_millis(20));
    assert_eq!(queue.lock().pending, 1);
    assert!(Storage::open(tmp.path(), "slow", 4096, 8192).is_err());
    release.send(())?;
    drop(guard);
    let mut successor = Storage::open(tmp.path(), "slow", 4096, 8192)?;
    successor.append(b"{}\n")?;
    Ok(())
}
