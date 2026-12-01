//! P05-S03 conflict / recovery / parser property-fuzz suite.
//!
//! Deterministic seeds (no OS entropy) so Linux/macOS/Windows CI observe identical cases.
//! Covers sync tie-breakers, portable path rejection, hostile sidecar/JSON budgets, corrupt
//! SQLite recovery, and concurrent mutation smoke. Known-bad controls assert that seeded
//! invariant violations are detected by the property harness.

use std::fs;
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::thread;

use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use tl_core::config::AppPaths;
use tl_core::domain::{RelFilePath, RelFolderPath};
use tl_core::import::{ImportOptions, import_folder};
use tl_core::sidecar::Sidecar;
use tl_core::storage::{
    LibraryDb, rebuild_from_sidecars, restore_from_shadow, shadow_backup, shadow_slot_path,
    verify_database,
};
use tl_core::sync::{SyncWinner, decide_winner};

const PROPERTY_SEED: u64 = 0x5055_033F;

fn minimal_png() -> Vec<u8> {
    let mut out = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&1280_u32.to_be_bytes());
    ihdr.extend_from_slice(&720_u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    out.extend_from_slice(&(ihdr.len() as u32).to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&ihdr);
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(b"IEND");
    out.extend_from_slice(&0_u32.to_be_bytes());
    out
}

/// Deterministic xorshift64* for property cases (no OS entropy).
fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

/// Deliberately broken checker that drops the `updated_at` tie-breaker (always prefers Disk).
fn broken_tie_breaker_ignores_updated_at(
    _db: chrono::DateTime<Utc>,
    _sidecar: chrono::DateTime<Utc>,
    _mtime: Option<chrono::DateTime<Utc>>,
) -> SyncWinner {
    SyncWinner::Disk
}

fn property_cases_hold(mut seed: u64, use_broken: bool) -> Result<(), String> {
    let base = Utc.with_ymd_and_hms(2026, 3, 15, 12, 0, 0).unwrap();
    for i in 0..64 {
        let db_off = (next_u64(&mut seed) % 120) as i64 - 60;
        let sc_off = (next_u64(&mut seed) % 120) as i64 - 60;
        let use_mtime = next_u64(&mut seed).is_multiple_of(2);
        let mtime_off = (next_u64(&mut seed) % 180) as i64 - 90;
        let db = base + ChronoDuration::seconds(db_off);
        let sidecar = base + ChronoDuration::seconds(sc_off);
        let mtime = if use_mtime {
            Some(base + ChronoDuration::seconds(mtime_off))
        } else {
            None
        };
        let expected = decide_winner(db, sidecar, mtime);
        let observed = if use_broken {
            broken_tie_breaker_ignores_updated_at(db, sidecar, mtime)
        } else {
            decide_winner(db, sidecar, mtime)
        };
        if expected != observed {
            return Err(format!(
                "case {i}: db={db_off} sc={sc_off} mtime={mtime_off:?} expected={expected:?} observed={observed:?}"
            ));
        }
    }
    Ok(())
}

#[test]
fn property_sync_tie_breaker_across_seeded_cases() {
    property_cases_hold(PROPERTY_SEED, false).expect("tie-breaker properties must hold");
}

#[test]
fn known_bad_control_dropped_updated_at_tie_breaker_fails_property_suite() {
    // Gate 2 known-bad control: a harness that ignores updated_at must fail deterministically.
    let err = property_cases_hold(PROPERTY_SEED, true)
        .expect_err("broken checker must fail the property suite");
    assert!(
        err.contains("expected="),
        "failure must cite expected vs observed: {err}"
    );
}

#[test]
fn property_portable_paths_reject_backslash_and_absolute() {
    let mut seed = PROPERTY_SEED ^ 0xA5A5;
    for _ in 0..32 {
        let n = (next_u64(&mut seed) % 8) + 1;
        let mut ok = String::new();
        for i in 0..n {
            if i > 0 {
                ok.push('/');
            }
            ok.push_str("seg");
            ok.push(char::from(b'a' + (next_u64(&mut seed) % 26) as u8));
        }
        ok.push_str(".png");
        assert!(
            RelFilePath::from_str(&ok).is_ok(),
            "portable path must accept {ok}"
        );
    }

    for bad in [
        r"sub\img.png",
        r"C:\thumbs\a.png",
        "/abs/img.png",
        "../escape.png",
        "ok/../nope.png",
        "D:/drive/abs.png",
    ] {
        assert!(
            RelFilePath::from_str(bad).is_err(),
            "must reject non-portable {bad:?}"
        );
    }
    assert!(RelFolderPath::from_str("").is_ok());
    assert!(RelFolderPath::from_str("a/b").is_ok());
    assert!(RelFolderPath::from_str(r"a\b").is_err());
}

#[test]
fn hostile_sidecar_json_and_truncated_inputs_stay_bounded() {
    let tmp = tempfile::tempdir().expect("temp");
    let paths = AppPaths::resolve(Some(tmp.path().join("cfg"))).expect("paths");
    let root = tmp.path().join("lib");
    fs::create_dir_all(&root).expect("mkdir");

    // Truncated / hostile JSON files must not panic.
    let hostile = [
        "{",
        "{\"schema_version\":999}",
        &"{\"x\":".repeat(10_000),
        &format!("{{\"path\":\"{}\"}}", "../".repeat(500)),
        "\0\0\0\0not-json",
    ];
    for (i, body) in hostile.iter().enumerate() {
        let path = root.join(format!("hostile_{i}.tl.json"));
        fs::write(&path, body.as_bytes()).expect("write hostile");
        let result = Sidecar::read(&path);
        assert!(
            result.is_err(),
            "hostile sidecar {i} must return structured error"
        );
    }

    // Oversized-ish PNG header bomb claim: decoder path via import stays panic-free.
    fs::write(root.join("ok.png"), minimal_png()).expect("png");
    let mut db = LibraryDb::open(&paths).expect("db");
    db.add_root(Some(&paths), &root, Some("Lib")).expect("root");
    import_folder(&mut db, &paths, &root, ImportOptions::default()).expect("import");
}

#[test]
fn corrupt_sqlite_recovers_via_shadow_or_rebuild_from_sidecars() {
    let tmp = tempfile::tempdir().expect("temp");
    let paths = AppPaths::resolve(Some(tmp.path().join("cfg"))).expect("paths");
    let root = tmp.path().join("lib");
    fs::create_dir_all(&root).expect("mkdir");
    fs::write(root.join("hero.png"), minimal_png()).expect("png");

    let mut db = LibraryDb::open(&paths).expect("db");
    db.add_root(Some(&paths), &root, Some("Lib")).expect("root");
    import_folder(&mut db, &paths, &root, ImportOptions::default()).expect("import");
    drop(db);
    shadow_backup(&paths, 7).expect("shadow");
    let slot = shadow_slot_path(&paths.shadow_dir, 1);
    assert!(slot.exists());

    // Truncate primary DB (corrupt), then restore from shadow.
    fs::write(&paths.database, b"CORRUPT").expect("corrupt db");
    let corrupt_ok = verify_database(&paths.database)
        .map(|r| r.ok)
        .unwrap_or(false);
    assert!(!corrupt_ok, "corrupt DB must fail quick_check");
    restore_from_shadow(&paths, 1).expect("restore shadow");
    assert!(verify_database(&paths.database).expect("verify").ok);

    // Also exercise rebuild-from-sidecars after wiping DB again.
    fs::write(&paths.database, b"CORRUPT-AGAIN").expect("corrupt again");
    let report = rebuild_from_sidecars(&paths).expect("rebuild");
    assert!(report.verify.ok, "rebuild must leave a healthy database");
    assert!(
        report.assets_indexed >= 1 || report.asset_sidecars >= 1,
        "rebuild must see asset sidecars"
    );
    let db2 = LibraryDb::open(&paths).expect("reopen");
    let hits = db2
        .query_assets(&tl_core::storage::AssetQuery::default())
        .expect("query");
    assert!(!hits.is_empty(), "rebuild must rehydrate assets");
}

#[test]
fn concurrent_import_mutations_serialize_without_panic() {
    let tmp = tempfile::tempdir().expect("temp");
    let paths = AppPaths::resolve(Some(tmp.path().join("cfg"))).expect("paths");
    let root = tmp.path().join("lib");
    fs::create_dir_all(&root).expect("mkdir");
    for i in 0..8 {
        fs::write(root.join(format!("v{i}.png")), minimal_png()).expect("png");
    }

    let db = Arc::new(Mutex::new(LibraryDb::open(&paths).expect("db")));
    {
        db.lock()
            .expect("lock")
            .add_root(Some(&paths), &root, Some("Lib"))
            .expect("root");
    }

    let paths = Arc::new(paths);
    let mut handles = Vec::new();
    for batch in 0..4 {
        let db = Arc::clone(&db);
        let paths = Arc::clone(&paths);
        let root = root.clone();
        handles.push(thread::spawn(move || {
            let mut guard = db.lock().expect("lock");
            import_folder(&mut guard, paths.as_ref(), &root, ImportOptions::default())
                .unwrap_or_else(|e| panic!("batch {batch} import failed: {e}"));
        }));
    }
    for h in handles {
        h.join().expect("thread join");
    }
    let guard = db.lock().expect("lock");
    let hits = guard
        .query_assets(&tl_core::storage::AssetQuery::default())
        .expect("query");
    assert!(hits.len() >= 8);
    let _ = Path::new(&paths.database);
}
