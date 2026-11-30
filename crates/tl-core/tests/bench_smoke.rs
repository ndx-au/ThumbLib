use tl_core::bench::{CorpusSpec, generate_synthetic_corpus};
use tl_core::config::AppPaths;
use tl_core::storage::{AssetQuery, FieldPredicate, LibraryDb};

#[test]
fn synthetic_corpus_smoke_and_explain_query_plan_uses_fts5_and_indexes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::resolve(Some(tmp.path().join("cfg"))).expect("paths");
    let report = generate_synthetic_corpus(
        &paths,
        CorpusSpec {
            asset_count: 200,
            seed: 42,
        },
    )
    .expect("generate 200-asset smoke corpus");

    assert!(report.verify.ok);
    assert_eq!(report.verify.table_counts["assets"], 200);
    assert_eq!(report.verify.table_counts["search_fts"], 200);
    assert!(report.verify.table_counts["renditions"] >= 400);
    assert!(report.verify.table_counts["folders"] >= 60);

    let db = LibraryDb::open_read_only(&paths.database).expect("open ro");
    let query = AssetQuery {
        collections: vec!["rust-deep-dives".into()],
        states: vec!["candidate".into()],
        fields: vec![FieldPredicate {
            key: "platform".into(),
            value: "youtube".into(),
        }],
        text: Some("borrow".into()),
        limit: 20,
        ..AssetQuery::default()
    };
    let plan = db.explain_query_plan(&query).expect("explain plan");
    let plan_joined = plan
        .iter()
        .map(|r| r.detail.as_str())
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(
        plan_joined.contains("search_fts"),
        "expected FTS5 virtual table in EXPLAIN QUERY PLAN, got: {plan_joined}"
    );
    let _hits = db.query_assets(&query).expect("query hits");
}
