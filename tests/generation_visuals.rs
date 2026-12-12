use certifications_api::{
    dal::fsm::sha256_hex,
    domain::generation_visuals::{
        self as visuals, GroundedSource, ReportVisualContext, SourceField, VisualKind,
    },
};
use serde_json::{Value, json};

fn report() -> GroundedSource {
    GroundedSource::from_report(
        "source-report",
        &"a".repeat(64),
        &[
            json!({"provider":"Alpha","revenue":10}),
            json!({"provider":"Beta","revenue":25}),
            json!({"provider":"Gamma","revenue":15}),
        ],
        &ReportVisualContext {
            fields: vec![
                field("provider", "Provider", "string", "dimension", None),
                field("revenue", "Revenue", "float", "measure", Some("USD")),
            ],
            title: "Synthetic aggregate revenue".into(),
            description: "Public demonstration aggregates".into(),
            equation: None,
            language: "en".into(),
            applied_filters: json!({}),
            visual: None,
        },
        false,
        "demo/revenue/by-provider",
    )
    .unwrap()
}
fn field(name: &str, label: &str, kind: &str, role: &str, unit: Option<&str>) -> SourceField {
    SourceField {
        name: name.into(),
        label: label.into(),
        field_type: kind.into(),
        role: role.into(),
        unit: unit.map(str::to_owned),
        decimals: None,
        missing_means: "no_data".into(),
        denominator_field: None,
        denominator_text: None,
    }
}
fn export(name: &str, png: &[u8]) {
    if let Ok(path) = std::env::var("CERTIFICATIONS_VISUAL_FIXTURE_DIR") {
        let path = std::path::PathBuf::from(path);
        assert!(path.is_absolute());
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join(format!("{name}.png")), png).unwrap();
    }
}
fn inspect_png(png: &[u8]) {
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png).unwrap();
    assert_eq!((image.width(), image.height()), (1024, 640));
    assert!(png.len() <= visuals::MAX_GENERATED_VISUAL_BYTES);
    let mut offset = 8;
    while offset < png.len() {
        let size = u32::from_be_bytes(png[offset..offset + 4].try_into().unwrap()) as usize;
        let kind = &png[offset + 4..offset + 8];
        assert!(
            [b"IHDR".as_slice(), b"IDAT".as_slice(), b"IEND".as_slice()].contains(&kind),
            "PNG must have no hidden text, URL, metadata or answer payload"
        );
        offset += 12 + size;
    }
    assert_eq!(offset, png.len());
}
#[test]
fn report_values_labels_units_and_source_identity_remain_bound_to_neutral_png() {
    let source = report();
    let offered = visuals::prepare(&source);
    assert_eq!(offered.len(), 2);
    let bar = offered
        .iter()
        .find(|v| v.candidate.visual == VisualKind::Bar)
        .unwrap();
    assert_eq!(bar.candidate.mapping["category"], ["provider"]);
    assert_eq!(bar.candidate.mapping["value"], ["revenue"]);
    assert_eq!(bar.candidate.rows[1]["revenue"], 25);
    assert_eq!(bar.candidate.fields[1].label, "Revenue");
    assert_eq!(bar.candidate.fields[1].unit.as_deref(), Some("USD"));
    assert_eq!(bar.payload_sha256, sha256_hex(&bar.png));
    assert_eq!(
        bar.report_external_ref.as_deref(),
        Some("demo/revenue/by-provider")
    );
    assert!(!bar.is_restricted);
    assert_eq!(bar.candidate.config, json!({}));
    inspect_png(&bar.png);
    export("revenue-bar", &bar.png);
    let repeated = visuals::prepare(&source);
    assert_eq!(bar.png, repeated[0].png);
    assert_eq!(bar.candidate.visual_ref, repeated[0].candidate.visual_ref);
    let mut relabeled = source.clone();
    relabeled.fields[1].label = "Cost".into();
    assert_ne!(
        visuals::prepare(&relabeled)[0].candidate.visual_ref,
        bar.candidate.visual_ref,
        "labels cannot silently swap under the same reference"
    );
}
#[test]
fn multilingual_csv_and_explicit_relations_produce_actual_pngs() {
    for (name, bytes) in [
        (
            "thai",
            "เดือน,รายรับ (บาท)\nมกราคม,100\nกุมภาพันธ์,200".as_bytes(),
        ),
        (
            "portuguese",
            "Mês,Receita (EUR)\nJaneiro,12\nFevereiro,24".as_bytes(),
        ),
    ] {
        let source = GroundedSource::from_table_text(name, bytes).unwrap();
        let offered = visuals::prepare(&source);
        assert_eq!(offered.len(), 2, "{name}");
        for visual in &offered {
            inspect_png(&visual.png);
        }
        for visual in &offered {
            let kind = match visual.candidate.visual {
                VisualKind::Bar => "bar",
                VisualKind::Table => "table",
                VisualKind::Relations => "relations",
            };
            export(&format!("{name}-{kind}"), &visual.png);
        }
    }
    let source=GroundedSource::from_table_text("relations",b"source,target,relation\nSun,Plant,powers\nPlant,Herbivore,feeds\nHerbivore,Predator,feeds").unwrap();
    let offered = visuals::prepare(&source);
    let graph = offered
        .iter()
        .find(|v| v.candidate.visual == VisualKind::Relations)
        .unwrap();
    inspect_png(&graph.png);
    export("source-relations", &graph.png);
    assert_eq!(graph.candidate.rows[0]["source"], "Sun");
    assert_eq!(graph.candidate.rows[0]["target"], "Plant");
}
#[test]
fn unstructured_ambiguous_missing_large_and_answer_key_sources_stay_text_only() {
    assert!(
        GroundedSource::from_table_text(
            "prose",
            b"A triangle has three sides. A square has four sides."
        )
        .is_none()
    );
    assert!(
        GroundedSource::from_table_text("broken", b"Name,Value\n\"unfinished,12\nOther,24")
            .is_none()
    );
    assert!(GroundedSource::from_table_text("duplicate", b"Name,Name\nA,12\nB,24").is_none());
    let mut source = report();
    source.rows[0]["revenue"] = Value::Null;
    assert!(visuals::prepare(&source).is_empty());
    let mut source = report();
    source.rows = vec![source.rows[0].clone(); 13];
    assert!(visuals::prepare(&source).is_empty());
    let mut source = report();
    source.fields[1].label = "Correct answer".into();
    assert!(visuals::prepare(&source).is_empty());
    assert!(GroundedSource::from_table_text("key", b"Question,answer_key\nQ1,A\nQ2,B").is_none());
}
#[test]
fn references_are_source_scoped_exact_and_do_not_accept_model_rows_styles_or_urls() {
    let source = report();
    let offered = visuals::prepare(&source);
    let reference = offered[0].candidate.visual_ref.clone();
    assert_eq!(
        visuals::select("source-report", std::slice::from_ref(&reference), &offered)
            .unwrap()
            .len(),
        1
    );
    assert!(visuals::select("other-source", std::slice::from_ref(&reference), &offered).is_err());
    assert!(
        visuals::select(
            "source-report",
            &["https://untrusted.example/answer.png".into()],
            &offered
        )
        .is_err()
    );
    assert!(visuals::select("source-report", &[reference.clone(), reference], &offered).is_err());
    assert!(
        visuals::select("source-report", &[], &offered)
            .unwrap()
            .is_empty()
    );
    let mut private = source;
    private.is_restricted = true;
    let private = visuals::prepare(&private);
    assert!(private.iter().all(|v| v.is_restricted));
}
#[test]
fn revenue_cost_and_mixed_units_use_faithful_table_without_invented_aggregation() {
    let mut source = report();
    source
        .fields
        .push(field("cost", "Cost", "float", "measure", Some("EUR")));
    for row in &mut source.rows {
        row["cost"] = json!(3);
    }
    let offered = visuals::prepare(&source);
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0].candidate.visual, VisualKind::Table);
    assert_eq!(offered[0].candidate.fields[1].unit.as_deref(), Some("USD"));
    assert_eq!(offered[0].candidate.fields[2].unit.as_deref(), Some("EUR"));
    assert_eq!(offered[0].candidate.rows[1]["revenue"], 25);
    assert_eq!(offered[0].candidate.rows[1]["cost"], 3);
    inspect_png(&offered[0].png);
    export("revenue-cost-table", &offered[0].png);
}
