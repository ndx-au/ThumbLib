use std::fs;
use std::path::Path;
use std::str::FromStr;

use chrono::{TimeZone, Utc};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tl_core::domain::{
    AssetId, NoteId, RelFilePath, RelFolderPath, RenditionFormat, RootId, StackId, TagNamespace,
    primary_rendition,
};
use tl_core::sidecar::{MAX_JSON_DEPTH, MAX_SIDECAR_BYTES, Sidecar, SidecarError};

const ASSET: &[u8] = include_bytes!("fixtures/ep42_hero.tl.json");
const STACK: &[u8] = include_bytes!("fixtures/ep42_ab_test.tlstack.json");

fn value(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("valid fixture JSON")
}

fn document(bytes: &[u8]) -> Sidecar {
    Sidecar::decode(bytes).expect("valid fixture sidecar")
}

#[test]
fn asset_and_stack_golden_round_trips() {
    let prd = include_str!("../../../PRD.md");
    let example = prd
        .split_once("#### Example Stack Sidecar (`ep42_ab_test.tlstack.json`)")
        .expect("PRD example heading")
        .1
        .split_once("```json\n")
        .expect("PRD example start")
        .1
        .split_once("\n```")
        .expect("PRD example end")
        .0;
    assert_eq!(value(example.as_bytes()), value(STACK));
    assert_eq!(document(example.as_bytes()), document(STACK));

    for fixture in [ASSET, STACK] {
        let expected = document(fixture);
        let encoded = expected.encode().expect("serialize v1");
        assert_eq!(value(&encoded), value(fixture));
        assert_eq!(document(&encoded), expected);
    }

    let Sidecar::Stack(stack) = document(STACK) else {
        panic!("stack fixture must decode as a stack");
    };
    assert_eq!(stack.tags.in_namespace(TagNamespace::State), ["testing"]);
    assert_eq!(stack.custom_fields.len(), 2);
    assert_eq!(stack.cover_asset_id, stack.members[0].asset_id);
    assert_eq!(
        stack.members[1].parent_asset_id,
        Some(stack.members[0].asset_id)
    );
    assert_eq!(stack.members[1].order, 1);
    assert_eq!(
        stack.members[1].agent_notes[0].body,
        "Keep room for the title."
    );
}

#[test]
fn primary_selection_uses_explicit_override_then_format_and_path() {
    let Sidecar::Asset(asset) = document(ASSET) else {
        panic!("asset fixture must decode as an asset");
    };
    assert_eq!(
        primary_rendition(&asset.renditions)
            .expect("primary")
            .format,
        RenditionFormat::Webp
    );

    let expected_order = [
        ("PNG", RenditionFormat::Png),
        ("webp", RenditionFormat::Webp),
        ("JPEG", RenditionFormat::Jpg),
        ("avif", RenditionFormat::Avif),
        ("jxl", RenditionFormat::Jxl),
        ("pcraft", RenditionFormat::Pcraft),
    ];
    let mut renditions = Vec::new();
    for (extension, format) in expected_order.iter().rev() {
        assert_eq!(RenditionFormat::from_extension(extension), Some(*format));
        let mut rendition = asset.renditions[0].clone();
        rendition.filename = format!("original.{extension}").parse().expect("filename");
        rendition.is_primary = false;
        rendition.format = *format;
        renditions.push(rendition);
    }
    let mut alternate = renditions.last().expect("PNG").clone();
    alternate.filename = "another.png".parse().expect("tie-break filename");
    renditions.push(alternate);
    assert_eq!(
        primary_rendition(&renditions)
            .expect("format tie")
            .filename
            .as_str(),
        "another.png"
    );
    renditions.pop();
    for (_, expected) in expected_order {
        assert_eq!(
            primary_rendition(&renditions).expect("fallback").format,
            expected
        );
        renditions.pop();
    }
    assert!(primary_rendition(&renditions).is_none());

    let mut raster = asset.renditions[0].clone();
    raster.is_primary = false;
    raster.format = RenditionFormat::Tga;
    raster.filename = "preview.tga".parse().expect("TGA filename");
    assert_eq!(
        RenditionFormat::from_extension("TGA"),
        Some(RenditionFormat::Tga)
    );
    let mut icon = raster.clone();
    icon.format = RenditionFormat::Ico;
    icon.filename = "preview.ico".parse().expect("ICO filename");
    assert_eq!(
        RenditionFormat::from_extension("ico"),
        Some(RenditionFormat::Ico)
    );
    let mut source = raster.clone();
    source.format = RenditionFormat::Pcraft;
    source.filename = "source.pcraft".parse().expect("source filename");
    assert_eq!(
        primary_rendition(&[source, raster, icon])
            .expect("common raster selected before layered source")
            .format,
        RenditionFormat::Ico
    );
}

#[test]
fn atomic_write_stamps_both_kinds_and_preserves_files_on_validation_failure() {
    let dir = tempfile::tempdir().expect("isolated sidecars");
    let asset_path = dir.path().join("ep42_hero.tl.json");
    let stack_path = dir.path().join("ep42_ab_test.tlstack.json");
    let mut asset = document(ASSET);
    let mut stack = document(STACK);
    for (sidecar, path) in [(&mut asset, &asset_path), (&mut stack, &stack_path)] {
        let original_time = sidecar.updated_at();
        let written = sidecar.write(path).expect("atomic save");
        assert_ne!(original_time, written);
        assert_eq!(sidecar.updated_at(), written);
        assert_eq!(Sidecar::read(path).expect("reload"), *sidecar);
        assert!(
            value(&fs::read(path).expect("read saved bytes"))["updated_at"]
                .as_str()
                .expect("timestamp text")
                .ends_with('Z')
        );
    }

    let old_bytes = fs::read(&asset_path).expect("read valid sidecar");
    let old_updated_at = asset.updated_at();
    let Sidecar::Asset(ref mut contents) = asset else {
        panic!("asset fixture must decode as an asset");
    };
    contents.renditions[0].is_primary = true;
    assert!(matches!(
        asset.write(&asset_path),
        Err(SidecarError::InvalidContents(_))
    ));
    assert_eq!(asset.updated_at(), old_updated_at);
    assert_eq!(fs::read(&asset_path).expect("original bytes"), old_bytes);
    assert_eq!(
        fs::read_dir(dir.path()).expect("remaining files").count(),
        2
    );
}

#[test]
fn hostile_paths_are_rejected_for_assets_and_stack_members_before_write() {
    let dir = tempfile::tempdir().expect("isolated sidecars");
    let invalid: Vec<String> =
        serde_json::from_str(include_str!("fixtures/invalid-rendition-paths.json"))
            .expect("hostile path fixture");
    for (fixture, pointer, name) in [
        (ASSET, "/renditions/0/filename", "ep42_hero.tl.json"),
        (
            STACK,
            "/members/0/renditions/0/filename",
            "ep42_ab_test.tlstack.json",
        ),
    ] {
        let dest = dir.path().join(name);
        let mut input = value(fixture);
        for path in &invalid {
            assert!(path.parse::<RelFilePath>().is_err(), "{path:?}");
            *input.pointer_mut(pointer).expect("fixture filename") = json!(path);
            let bytes = serde_json::to_vec(&input).expect("encode hostile fixture");
            let result = Sidecar::decode(&bytes).and_then(|mut document| document.write(&dest));
            assert!(
                matches!(result, Err(SidecarError::InvalidRelativePath { .. })),
                "{path:?}: {result:?}"
            );
            assert!(!dest.exists());
        }
    }
    let nested: RelFilePath = "été/東京 & Grid.PNG"
        .parse()
        .expect("Unicode portable path");
    assert_eq!(
        nested.under(Path::new("root")),
        Path::new("root").join("été").join("東京 & Grid.PNG")
    );
    assert_eq!(nested.as_str(), "été/東京 & Grid.PNG");
    assert!(
        "".parse::<RelFolderPath>()
            .expect("root folder")
            .to_native_path()
            .as_os_str()
            .is_empty()
    );
    assert!("a/../b".parse::<RelFolderPath>().is_err());
}

#[test]
fn unknown_or_missing_versions_fail_closed() {
    for fixture in [ASSET, STACK] {
        let mut input = value(fixture);
        input["schema_version"] = json!(99);
        assert!(matches!(
            Sidecar::decode(&serde_json::to_vec(&input).expect("version fixture")),
            Err(SidecarError::UnsupportedSchemaVersion(99))
        ));
        input
            .as_object_mut()
            .expect("sidecar object")
            .remove("schema_version");
        assert!(matches!(
            Sidecar::decode(&serde_json::to_vec(&input).expect("missing version fixture")),
            Err(SidecarError::Json(_))
        ));
    }
    assert!(matches!(
        Sidecar::decode(br#"{"schema_version":99}"#),
        Err(SidecarError::UnsupportedSchemaVersion(99))
    ));
    assert!(matches!(
        Sidecar::decode(br#"{"schema_version":99,"kind":{"name":"asset"}}"#),
        Err(SidecarError::UnsupportedSchemaVersion(99))
    ));
    assert!(matches!(
        Sidecar::decode(br#"{"schema_version":1,"kind":{"name":"asset"}}"#),
        Err(SidecarError::Json(_))
    ));
}

#[test]
fn custom_field_named_filename_is_not_reported_as_a_rendition_path_error() {
    for fixture in [ASSET, STACK] {
        let mut input = value(fixture);
        input["custom_fields"]["filename"] = json!([1, 2, 3]);
        let bytes = serde_json::to_vec(&input).expect("custom field fixture");
        assert!(matches!(
            Sidecar::decode(&bytes),
            Err(SidecarError::Json(_))
        ));
    }

    let mut stack = value(STACK);
    stack["members"][0]["custom_fields_override"]["filename"] = Value::Null;
    let bytes = serde_json::to_vec(&stack).expect("member custom field fixture");
    assert!(matches!(
        Sidecar::decode(&bytes),
        Err(SidecarError::Json(_))
    ));
}

#[test]
fn identifiers_reject_ulid_overflow_without_losing_valid_values() {
    const OVERFLOW: &str = "80000000000000000000000000";
    const MAX: &str = "7ZZZZZZZZZZZZZZZZZZZZZZZZZ";
    fn check<T: FromStr + DeserializeOwned + ToString>() {
        assert!(
            OVERFLOW.parse::<T>().is_err(),
            "overflowing ULID was accepted"
        );
        assert!(serde_json::from_value::<T>(json!(OVERFLOW)).is_err());
        let maximum = MAX.parse::<T>().ok().expect("largest valid ULID");
        assert_eq!(maximum.to_string(), MAX);
        let lower = serde_json::from_value::<T>(json!(MAX.to_ascii_lowercase()))
            .expect("case-insensitive ULID");
        assert_eq!(lower.to_string(), MAX);
    }
    check::<AssetId>();
    check::<StackId>();
    check::<RootId>();
    check::<NoteId>();
    for (fixture, field) in [(ASSET, "asset_id"), (STACK, "stack_id")] {
        let mut input = value(fixture);
        input[field] = json!(OVERFLOW);
        assert!(matches!(
            Sidecar::decode(&serde_json::to_vec(&input).expect("invalid ID fixture")),
            Err(SidecarError::Json(_))
        ));
    }
}

#[test]
fn timestamps_stay_in_the_rfc3339_utc_range_on_read_and_write() {
    let invalid = [
        "+10000-12-31T23:59:59Z",
        "9999-12-31T23:59:59-01:00",
        "0000-01-01T00:00:00+01:00",
    ];
    for fixture in [ASSET, STACK] {
        for field in ["/updated_at", "/agent_notes/0/created_at"] {
            let mut input = value(fixture);
            for timestamp in invalid {
                *input.pointer_mut(field).expect("timestamp field") = json!(timestamp);
                assert!(
                    matches!(
                        Sidecar::decode(&serde_json::to_vec(&input).expect("invalid date fixture")),
                        Err(SidecarError::Json(_))
                    ),
                    "accepted {timestamp} in {field}"
                );
            }
            *input.pointer_mut(field).expect("timestamp field") =
                json!("2026-11-30T03:00:00+01:00");
            let decoded = document(&serde_json::to_vec(&input).expect("offset date fixture"));
            assert_eq!(
                value(&decoded.encode().expect("canonical UTC"))
                    .pointer(field)
                    .and_then(Value::as_str),
                Some("2026-11-30T02:00:00Z")
            );
        }
    }
    let expanded = Utc
        .with_ymd_and_hms(10_000, 1, 1, 0, 0, 0)
        .single()
        .expect("representable in Chrono");
    for fixture in [ASSET, STACK] {
        let mut sidecar = document(fixture);
        match &mut sidecar {
            Sidecar::Asset(asset) => asset.updated_at = expanded,
            Sidecar::Stack(stack) => stack.updated_at = expanded,
        }
        assert!(matches!(sidecar.encode(), Err(SidecarError::Json(_))));

        let mut sidecar = document(fixture);
        match &mut sidecar {
            Sidecar::Asset(asset) => asset.agent_notes[0].created_at = expanded,
            Sidecar::Stack(stack) => stack.agent_notes[0].created_at = expanded,
        }
        assert!(matches!(sidecar.encode(), Err(SidecarError::Json(_))));
    }
}

#[test]
fn byte_limit_applies_to_in_memory_and_file_inputs() {
    let dir = tempfile::tempdir().expect("isolated sidecars");
    let path = dir.path().join("oversized.tl.json");
    let mut bytes = ASSET.to_vec();
    bytes.resize(MAX_SIDECAR_BYTES, b' ');
    assert_eq!(document(&bytes), document(ASSET));
    bytes.push(b' ');
    assert!(matches!(
        Sidecar::decode(&bytes),
        Err(SidecarError::TooLarge)
    ));
    fs::write(&path, &bytes).expect("oversized fixture");
    assert!(matches!(Sidecar::read(&path), Err(SidecarError::TooLarge)));
}

#[test]
fn depth_limit_handles_nested_arrays_and_objects_before_decoding() {
    let mut bytes = String::from_utf8(ASSET.to_vec()).expect("UTF-8 fixture");
    bytes.truncate(bytes.trim_end().len() - 1);
    let with_depth = |levels: usize| {
        format!(
            "{bytes},\"extra\":{}0{}}}",
            "[{\"inner\":".repeat(levels),
            "}]".repeat(levels)
        )
    };
    let at_limit = format!(
        "{bytes},\"extra\":{}0{}}}",
        "[".repeat(MAX_JSON_DEPTH - 1),
        "]".repeat(MAX_JSON_DEPTH - 1)
    );
    assert_eq!(document(at_limit.as_bytes()), document(ASSET));
    let nested = with_depth(256);
    assert!(matches!(
        Sidecar::decode(nested.as_bytes()),
        Err(SidecarError::TooDeep)
    ));
}
