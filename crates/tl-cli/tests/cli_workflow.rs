use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn tl_bin() -> &'static str {
    env!("CARGO_BIN_EXE_tl")
}

fn run_tl(cfg_dir: &Path, home_dir: &Path, args: &[&str]) -> Output {
    Command::new(tl_bin())
        .env("HOME", home_dir)
        .env("XDG_CONFIG_HOME", home_dir.join(".config"))
        .env("XDG_CACHE_HOME", home_dir.join(".cache"))
        .arg("--config-dir")
        .arg(cfg_dir)
        .args(args)
        .output()
        .expect("spawn tl")
}

fn assert_tl_ok(out: &Output, step: &str) {
    assert!(
        out.status.success(),
        "{step} failed (status={:?})\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn assert_tl_err(out: &Output, step: &str) {
    assert!(
        !out.status.success(),
        "{step} unexpectedly succeeded\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn parse_single_line_json(bytes: &[u8]) -> Value {
    let text = std::str::from_utf8(bytes).expect("valid utf8");
    let trimmed = text.trim_end_matches('\n');
    assert!(
        !trimmed.contains('\n'),
        "expected compact single-line JSON, got:\n{trimmed}"
    );
    serde_json::from_str(trimmed).expect("valid json")
}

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

fn hash_file(path: &Path) -> blake3::Hash {
    blake3::hash(&fs::read(path).expect("read file"))
}

#[test]
fn gate1_full_cli_workflow_projection_and_known_bad_controls() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = tmp.path().join("cfg");
    let home = tmp.path().join("home_sentinel");
    let root = tmp.path().join("library");
    let ep42 = root.join("ep42");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&ep42).expect("mkdir ep42");

    // Multi-format stem + companion .xmp + 2 stack variants
    fs::write(ep42.join("hero_a.png"), minimal_png()).expect("write hero_a.png");
    fs::write(ep42.join("hero_a.webp"), b"RIFF\x10\0\0\0WEBPdummy").expect("write hero_a.webp");
    fs::write(ep42.join("hero_b.png"), minimal_png()).expect("write hero_b.png");
    fs::write(ep42.join("hero_c.png"), minimal_png()).expect("write hero_c.png");
    let xmp_src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tl-core/tests/fixtures/xmp/adobe_bridge.xmp");
    fs::copy(&xmp_src, ep42.join("hero_a.xmp")).expect("copy xmp");
    let xmp_hash_before = hash_file(&ep42.join("hero_a.xmp"));
    let png_hash_before = hash_file(&ep42.join("hero_a.png"));

    // 1. roots add & list
    let out = run_tl(
        &cfg,
        &home,
        &[
            "roots",
            "add",
            root.to_str().unwrap(),
            "--label",
            "Main",
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "roots add failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let added = parse_single_line_json(&out.stdout);
    assert_eq!(added["label"], "Main");

    // 2. import --parse-xmp
    let out = run_tl(
        &cfg,
        &home,
        &["import", root.to_str().unwrap(), "--parse-xmp", "--json"],
    );
    assert!(
        out.status.success(),
        "import failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let imported = parse_single_line_json(&out.stdout);
    assert_eq!(imported["assets_created"], 3);
    assert_eq!(hash_file(&ep42.join("hero_a.xmp")), xmp_hash_before);
    assert_eq!(hash_file(&ep42.join("hero_a.png")), png_hash_before);

    // Query to grab asset_ids
    let out = run_tl(
        &cfg,
        &home,
        &[
            "query",
            "--json",
            "--fields",
            "asset_id,stem,path,tags,state",
        ],
    );
    assert!(
        out.status.success(),
        "query failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows = parse_single_line_json(&out.stdout);
    let arr = rows.as_array().expect("query array");
    assert_eq!(arr.len(), 3);
    let expected_keys: BTreeSet<String> = ["asset_id", "stem", "path", "tags", "state"]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
    for obj in arr {
        let keys: BTreeSet<String> = obj.as_object().expect("obj").keys().cloned().collect();
        assert_eq!(keys, expected_keys, "strict --fields projection violated");
    }

    let id_a = arr.iter().find(|r| r["stem"] == "hero_a").unwrap()["asset_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let id_b = arr.iter().find(|r| r["stem"] == "hero_b").unwrap()["asset_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let id_c = arr.iter().find(|r| r["stem"] == "hero_c").unwrap()["asset_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 3. tag add & rm
    let out = run_tl(
        &cfg,
        &home,
        &[
            "tag",
            "add",
            &id_a,
            "--type",
            "user",
            "youtube-thumb",
            "bold",
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "tag add failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = run_tl(
        &cfg,
        &home,
        &["tag", "rm", &id_a, "--type", "user", "bold", "--json"],
    );
    assert_tl_ok(&out, "tag rm");

    // 4. field define, set, list, rm
    let out = run_tl(
        &cfg,
        &home,
        &[
            "field",
            "define",
            "ctr_percent",
            "--label",
            "CTR %",
            "--type",
            "number",
            "--json",
        ],
    );
    assert_tl_ok(&out, "field define ctr_percent");
    let out = run_tl(
        &cfg,
        &home,
        &[
            "field",
            "define",
            "platform",
            "--label",
            "Platform",
            "--type",
            "single_select",
            "--option",
            "youtube",
            "--option",
            "shorts",
            "--json",
        ],
    );
    assert_tl_ok(&out, "field define platform");
    let out = run_tl(
        &cfg,
        &home,
        &["field", "set", &id_a, "ctr_percent", "6.8", "--json"],
    );
    assert_tl_ok(&out, "field set ctr_percent");
    let out = run_tl(
        &cfg,
        &home,
        &["field", "set", &id_a, "platform", "youtube", "--json"],
    );
    assert_tl_ok(&out, "field set platform");

    // 5. note add
    let out = run_tl(
        &cfg,
        &home,
        &[
            "note",
            "add",
            &id_a,
            "--author",
            "claude-code",
            "Winner in A/B test",
            "--json",
        ],
    );
    assert_tl_ok(&out, "note add");

    // 6. stack create, add, set-cover, remove
    let out = run_tl(
        &cfg,
        &home,
        &[
            "stack",
            "create",
            &id_a,
            &id_b,
            "--title",
            "EP42 Split",
            "--slug",
            "ep42_split",
            "--cover",
            &id_a,
            "--json",
        ],
    );
    assert!(
        out.status.success(),
        "stack create failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stack = parse_single_line_json(&out.stdout);
    let stack_id = stack["stack_id"].as_str().unwrap().to_owned();
    assert_eq!(stack["members"].as_array().unwrap().len(), 2);

    let out = run_tl(&cfg, &home, &["stack", "add", &stack_id, &id_c, "--json"]);
    assert_tl_ok(&out, "stack add");
    let out = run_tl(
        &cfg,
        &home,
        &["stack", "set-cover", &stack_id, &id_b, "--json"],
    );
    assert_tl_ok(&out, "stack set-cover");
    let out = run_tl(
        &cfg,
        &home,
        &["stack", "remove", &stack_id, &id_c, "--json"],
    );
    assert_tl_ok(&out, "stack remove");
    assert!(ep42.join("hero_c.tl.json").is_file());

    // 7. query --json --fields path,tags,state with FTS5 --text + --field
    let out = run_tl(
        &cfg,
        &home,
        &[
            "query",
            "--field",
            "platform=youtube",
            "--text",
            "Winner",
            "--json",
            "--fields",
            "path,tags,state",
        ],
    );
    assert!(
        out.status.success(),
        "filtered query failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let filtered = parse_single_line_json(&out.stdout);
    assert_eq!(filtered.as_array().unwrap().len(), 1);
    let keys: BTreeSet<String> = filtered[0].as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        BTreeSet::from(["path".into(), "tags".into(), "state".into()])
    );

    // 8. info --include-notes --include-stack --json
    let out = run_tl(
        &cfg,
        &home,
        &[
            "info",
            &id_a,
            "--include-notes",
            "--include-stack",
            "--json",
        ],
    );
    assert_tl_ok(&out, "info");
    let info = parse_single_line_json(&out.stdout);
    assert_eq!(info["stack"]["stack_id"], stack_id);
    assert_eq!(info["stack"]["cover_asset_id"], id_b);
    assert!(info["agent_notes"].as_array().unwrap().len() >= 2);

    // 9. Gate 1 KNOWN-BAD CONTROLS (verify non-zero exit, structured JSON error, unchanged sidecars)
    let stack_sidecar_path = ep42.join("ep42_split.tlstack.json");
    let hero_c_sidecar = ep42.join("hero_c.tl.json");
    let stack_hash_before = hash_file(&stack_sidecar_path);
    let c_hash_before = hash_file(&hero_c_sidecar);

    // Control 1: unknown --fields
    let out = run_tl(
        &cfg,
        &home,
        &["query", "--json", "--fields", "path,does_not_exist"],
    );
    assert_tl_err(&out, "query unknown --fields");
    let err = parse_single_line_json(&out.stderr);
    assert_eq!(err["error"], "unknown_field");
    assert!(err["message"].as_str().unwrap().contains("does_not_exist"));

    // Control 2: invalid tag namespace
    let out = run_tl(
        &cfg,
        &home,
        &[
            "tag",
            "add",
            &id_c,
            "--type",
            "bogus_namespace",
            "foo",
            "--json",
        ],
    );
    assert_tl_err(&out, "tag add bogus namespace");
    let err = parse_single_line_json(&out.stderr);
    assert_eq!(err["error"], "invalid_tag_namespace");
    assert_eq!(hash_file(&hero_c_sidecar), c_hash_before);

    // Control 3a: mismatched Number custom field
    let out = run_tl(
        &cfg,
        &home,
        &[
            "field",
            "set",
            &id_c,
            "ctr_percent",
            "not_a_number",
            "--json",
        ],
    );
    assert_tl_err(&out, "field set non-number");
    let err = parse_single_line_json(&out.stderr);
    assert_eq!(err["error"], "invalid_custom_field_value");
    assert_eq!(hash_file(&hero_c_sidecar), c_hash_before);

    // Control 3b: mismatched SingleSelect custom field
    let out = run_tl(
        &cfg,
        &home,
        &[
            "field",
            "set",
            &id_c,
            "platform",
            "invalid_option",
            "--json",
        ],
    );
    assert_tl_err(&out, "field set invalid option");
    let err = parse_single_line_json(&out.stderr);
    assert_eq!(err["error"], "invalid_custom_field_value");
    assert_eq!(hash_file(&hero_c_sidecar), c_hash_before);
    assert_eq!(hash_file(&stack_sidecar_path), stack_hash_before);

    // 10. CLI entry-point checks for Gate 3 (sync --report) and Gate 4 (db shadow-backup/verify/rebuild)
    let out = run_tl(&cfg, &home, &["sync", "--report", "--json"]);
    assert_tl_ok(&out, "sync --report");
    let sync_rep = parse_single_line_json(&out.stdout);
    assert_eq!(sync_rep["mode"], "report");

    let out = run_tl(&cfg, &home, &["db", "shadow-backup", "--json"]);
    assert_tl_ok(&out, "db shadow-backup");
    let out = run_tl(&cfg, &home, &["db", "verify", "--json"]);
    assert_tl_ok(&out, "db verify");

    // Corrupt DB -> verify fails -> rebuild-from-sidecars restores 100% parity
    fs::write(cfg.join("thumblib.sqlite"), [0_u8; 32]).expect("corrupt db");
    let out = run_tl(&cfg, &home, &["db", "verify", "--json"]);
    assert_tl_err(&out, "db verify after corruption");
    let out = run_tl(&cfg, &home, &["db", "rebuild-from-sidecars", "--json"]);
    assert_tl_ok(&out, "db rebuild-from-sidecars");
    let rebuilt = parse_single_line_json(&out.stdout);
    assert_eq!(rebuilt["assets_indexed"], 3);
    assert_eq!(rebuilt["verify"]["ok"], true);

    // Verify zero writes to $HOME sentinel!
    assert_eq!(
        fs::read_dir(&home).expect("read home").count(),
        0,
        "tl must never write into $HOME when --config-dir is set"
    );
}

#[test]
fn stack_collision_preserves_sidecars_and_complete_rebuild() {
    let tmp = tl_core::test_support::disk_tempdir().expect("disk tempdir");
    let cfg = tmp.path().join("cfg");
    let root = tmp.path().join("library");
    fs::create_dir(&root).expect("library directory");
    let paths = ["a.png", "b.png", "c.png", "d.png"].map(|name| root.join(name));
    for (i, path) in paths.iter().enumerate() {
        image::RgbImage::from_pixel(1, 1, image::Rgb([i as u8, 0, 0]))
            .save(path)
            .expect("write valid PNG");
    }
    let args = paths
        .each_ref()
        .map(|path| path.to_str().expect("UTF-8 path"));
    let tl = |args: &[&str]| run_tl(&cfg, tmp.path(), args);
    let success = |args: &[&str]| {
        let out = tl(args);
        assert_tl_ok(&out, &args.join(" "));
        parse_single_line_json(&out.stdout)
    };
    let info = |id: &str| success(&["info", id, "--include-stack", "--include-notes", "--json"]);
    let root_arg = root.to_str().expect("UTF-8 root");
    success(&["roots", "add", root_arg, "--json"]);
    success(&["import", root_arg, "--json"]);
    let ids = args.map(|path| {
        info(path)["asset_id"]
            .as_str()
            .expect("asset ID")
            .to_owned()
    });
    success(&[
        "tag",
        "add",
        &ids[0],
        "--type",
        "state",
        "candidate",
        "--json",
    ]);
    success(&[
        "field", "define", "rating", "--label", "Rating", "--type", "number", "--json",
    ]);
    success(&["field", "set", &ids[0], "rating", "5", "--json"]);
    success(&[
        "note",
        "add",
        &ids[0],
        "--author",
        "editor",
        "Original variant",
        "--json",
    ]);

    // Racing distinct sets through the real CLI must produce one winner.
    let files = ["a", "b", "c", "d"].map(|stem| root.join(format!("{stem}.tl.json")));
    let original = files.each_ref().map(|path| hash_file(path));
    let barrier = std::sync::Barrier::new(2);
    let (first, second) = std::thread::scope(|scope| {
        let start = |pair: [&str; 2], slug: &str| {
            barrier.wait();
            tl(&[
                "stack", "create", pair[0], pair[1], "--slug", slug, "--json",
            ])
        };
        let first = scope.spawn(move || start([args[0], args[1]], "episode"));
        let second = scope.spawn(move || start([args[2], args[3]], "Episode"));
        (
            first.join().expect("first stack"),
            second.join().expect("second stack"),
        )
    });
    let (winner, loser, winner_indices, loser_indices) = if first.status.success() {
        (first, second, [0, 1], [2, 3])
    } else {
        (second, first, [2, 3], [0, 1])
    };
    assert_tl_ok(&winner, "racing stack creation");
    assert_tl_err(&loser, "racing collision");
    assert_eq!(
        parse_single_line_json(&loser.stderr)["error"],
        "stack_destination_exists"
    );
    let winner = parse_single_line_json(&winner.stdout);
    let winner_sidecar = root.join("episode.tlstack.json");
    let winner_hash = hash_file(&winner_sidecar);
    for (order, i) in winner_indices.into_iter().enumerate() {
        assert_eq!(winner["members"][order]["asset_id"], ids[i]);
        assert_eq!(info(&ids[i])["stack_id"], winner["stack_id"]);
    }

    let [c, d] = loser_indices;
    for slug in ["episode", "EPISODE"] {
        let out = tl(&[
            "stack", "create", &ids[c], &ids[d], "--slug", slug, "--json",
        ]);
        assert_tl_err(&out, "repeated collision");
        assert_eq!(
            parse_single_line_json(&out.stderr)["error"],
            "stack_destination_exists"
        );
        assert_eq!(hash_file(&winner_sidecar), winner_hash);
        for i in loser_indices {
            assert_eq!(hash_file(&files[i]), original[i]);
            let detail = info(&ids[i]);
            assert_eq!(detail["asset_id"], ids[i]);
            assert!(detail["stack_id"].is_null());
        }
    }
    // An oddly cased destination copied from a case-sensitive volume is occupied too.
    let imported = root.join("Imported.tlstack.json");
    fs::copy(&winner_sidecar, &imported).expect("copy mixed-case destination");
    let out = tl(&[
        "stack", "create", &ids[c], &ids[d], "--slug", "imported", "--json",
    ]);
    assert_tl_err(&out, "case-folded disk collision");
    assert_eq!(
        parse_single_line_json(&out.stderr)["error"],
        "stack_destination_exists"
    );
    assert_eq!(hash_file(&imported), winner_hash);
    fs::remove_file(imported).expect("remove copied control");
    success(&[
        "stack", "create", &ids[c], &ids[d], "--slug", "other", "--json",
    ]);

    let parity = || {
        ids.iter()
            .map(|id| {
                let out = tl(&["info", id, "--include-stack", "--include-notes", "--json"]);
                out.status.success().then(|| {
                    let data = parse_single_line_json(&out.stdout);
                    serde_json::json!({
                        "id": data["asset_id"],
                        "stack": data["stack_id"],
                        "members": data["stack"]["members"],
                        "tags": data["tags"],
                        "fields": data["custom_fields"],
                        "notes": data["agent_notes"],
                        "rendition_roles": data["renditions"].as_array().expect("renditions")
                            .iter().map(|rendition| &rendition["role"]).collect::<Vec<_>>(),
                    })
                })
            })
            .collect::<Vec<_>>()
    };
    let expected = parity();
    assert!(expected.iter().all(Option::is_some));
    let data_a = expected[0].as_ref().expect("first asset");
    assert_eq!(data_a["tags"]["state"][0], "candidate");
    assert!(data_a["fields"].get("rating").is_some());
    assert_eq!(data_a["notes"][0]["body"], "Original variant");
    assert_eq!(data_a["rendition_roles"][0], "master");

    success(&["db", "rebuild-from-sidecars", "--json"]);
    assert_eq!(parity(), expected, "full recovery parity");

    // Reproduce the pre-pivot overwrite with valid JSON. The same parity
    // check must reject a healthy database that has lost the original members.
    fs::copy(root.join("other.tlstack.json"), winner_sidecar).expect("overwrite control");
    let report = success(&["db", "rebuild-from-sidecars", "--json"]);
    assert_eq!(report["verify"]["ok"], true);
    let after_loss = parity();
    assert_ne!(
        after_loss, expected,
        "rebuild parity must catch member loss"
    );
    for i in winner_indices {
        assert!(
            after_loss[i].is_none(),
            "control should lose original member {i}"
        );
    }
}
