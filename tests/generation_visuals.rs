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

#[test]
fn markdown_table_after_prose_and_formatted_numbers_parse_cleanly() {
    let md = "# Quarterly Performance\n\nSummary metrics from the quarterly review:\n\n| Region | Revenue | Accuracy | Users |\n| --- | ---: | ---: | ---: |\n| North | $120,000 | 98.5% | 1,234 |\n| South | R$ 5,400.50 | 91.2% | 567 |\n\nNotes: values are verified.\n";
    let source = GroundedSource::from_table_text("md-prose", md.as_bytes()).unwrap();
    assert_eq!(source.fields.len(), 4);
    assert_eq!(source.rows.len(), 2);
    assert_eq!(source.rows[0]["Region"], "North");
    assert_eq!(source.rows[0]["Revenue"], 120000.0);
    assert_eq!(source.rows[0]["Accuracy"], 98.5);
    assert_eq!(source.rows[0]["Users"], 1234.0);
    assert_eq!(source.rows[1]["Revenue"], 5400.5);
    assert_eq!(visuals::parse_formatted_number("$120,000"), Some(120000.0));
    assert_eq!(
        visuals::parse_formatted_number("R$ 5,400.50"),
        Some(5400.5)
    );
    assert_eq!(visuals::parse_formatted_number("98.5%"), Some(98.5));
    assert_eq!(visuals::parse_formatted_number("1,234"), Some(1234.0));
    assert_eq!(visuals::parse_formatted_number("2026-01-01"), None);
    assert_eq!(visuals::parse_formatted_number("v2.3.0"), None);
}

#[test]
fn visual_spec_validator_accepts_grounded_charts_tables_and_diagrams() {
    let prose = "Report metrics: Alpha revenue $120,000 (98.5% precision, 1,234 cases), Beta revenue R$ 5,400.50 (91.2% precision, 567 cases).";

    let hbar = json!({
        "visual": "hbar",
        "title": "Revenue by model",
        "fields": [
            {"name": "model", "label": "Model", "type": "string", "role": "dimension"},
            {"name": "revenue", "label": "Revenue", "type": "float", "role": "measure", "unit": "USD"}
        ],
        "rows": [
            {"model": "Alpha", "revenue": "$120,000"},
            {"model": "Beta", "revenue": "R$ 5,400.50"}
        ],
        "mapping": {"category": ["model"], "value": ["revenue"]}
    });
    let normalized = visuals::validate_and_normalize_visual_spec(&hbar, Some(prose)).unwrap();
    assert_eq!(normalized["visual"], "hbar");
    assert_eq!(normalized["rows"][0]["revenue"], 120000.0);
    assert_eq!(normalized["rows"][1]["revenue"], 5400.5);

    let table = json!({
        "visual": "table",
        "title": "Precision comparison",
        "fields": [
            {"name": "model", "label": "Model", "type": "string", "role": "dimension"},
            {"name": "precision", "label": "Precision", "type": "float", "role": "measure"},
            {"name": "cases", "label": "Cases", "type": "integer", "role": "measure"}
        ],
        "rows": [
            {"model": "Alpha", "precision": 0.985, "cases": "1,234"},
            {"model": "Beta", "precision": "91.2%", "cases": 567}
        ],
        "mapping": {"columns": ["model", "precision", "cases"]}
    });
    let normalized_table =
        visuals::validate_and_normalize_visual_spec(&table, Some(prose)).unwrap();
    assert_eq!(normalized_table["rows"][0]["cases"], 1234);
    assert_eq!(normalized_table["rows"][0]["precision"], 0.985);
    assert_eq!(normalized_table["rows"][1]["precision"], 91.2);

    let line = json!({
        "visual": "line",
        "title": "Monthly throughput",
        "fields": [
            {"name": "month", "label": "Month", "type": "date", "role": "dimension"},
            {"name": "count", "label": "Count", "type": "integer", "role": "measure"}
        ],
        "rows": [
            {"month": "2026-01-01", "count": 1234},
            {"month": "2026-02-01", "count": 567}
        ],
        "mapping": {"x": ["month"], "values": ["count"]}
    });
    assert!(visuals::validate_and_normalize_visual_spec(&line, Some(prose)).is_ok());

    let donut = json!({
        "visual": "donut",
        "title": "Case distribution",
        "fields": [
            {"name": "model", "label": "Model", "type": "string", "role": "dimension"},
            {"name": "cases", "label": "Cases", "type": "integer", "role": "measure"}
        ],
        "rows": [
            {"model": "Alpha", "cases": 1234},
            {"model": "Beta", "cases": 567}
        ],
        "mapping": {"category": ["model"], "value": ["cases"]}
    });
    assert!(visuals::validate_and_normalize_visual_spec(&donut, Some(prose)).is_ok());

    let dag = json!({
        "visual": "layeredDag",
        "title": "Processing pipeline",
        "fields": [
            {"name": "src", "label": "From", "type": "string", "role": "dimension"},
            {"name": "dst", "label": "To", "type": "string", "role": "dimension"},
            {"name": "edge", "label": "Relation", "type": "string", "role": "dimension"}
        ],
        "rows": [
            {"src": "Ingest", "dst": "Validate", "edge": "checks"},
            {"src": "Validate", "dst": "Store"}
        ],
        "mapping": {"source": ["src"], "target": ["dst"], "label": ["edge"]}
    });
    let normalized_dag = visuals::validate_and_normalize_visual_spec(&dag, None).unwrap();
    assert_eq!(normalized_dag["rows"][1]["edge"], "");
}

#[test]
fn visual_spec_validator_rejects_answer_leaks_urls_cycles_and_ungrounded_numbers() {
    let prose = "Alpha achieved 98.5% and Beta achieved 91.2%.";

    let answer_title = json!({
        "visual": "bar",
        "title": "Correct answer comparison",
        "fields": [
            {"name": "m", "label": "Model", "type": "string", "role": "dimension"},
            {"name": "v", "label": "Score", "type": "percent", "role": "measure"}
        ],
        "rows": [{"m": "Alpha", "v": 98.5}, {"m": "Beta", "v": 91.2}],
        "mapping": {"category": ["m"], "value": ["v"]}
    });
    assert_eq!(
        visuals::validate_and_normalize_visual_spec(&answer_title, Some(prose)),
        Err("answer_leak_title")
    );

    let gabarito_field = json!({
        "visual": "bar",
        "title": "Model scores",
        "fields": [
            {"name": "gabarito", "label": "Model", "type": "string", "role": "dimension"},
            {"name": "v", "label": "Score", "type": "percent", "role": "measure"}
        ],
        "rows": [{"gabarito": "Alpha", "v": 98.5}, {"gabarito": "Beta", "v": 91.2}],
        "mapping": {"category": ["gabarito"], "value": ["v"]}
    });
    assert_eq!(
        visuals::validate_and_normalize_visual_spec(&gabarito_field, Some(prose)),
        Err("answer_leak_field")
    );

    let highlight_row = json!({
        "visual": "bar",
        "title": "Model scores",
        "fields": [
            {"name": "m", "label": "Model", "type": "string", "role": "dimension"},
            {"name": "v", "label": "Score", "type": "percent", "role": "measure"}
        ],
        "rows": [
            {"m": "Alpha", "v": 98.5, "highlight": true},
            {"m": "Beta", "v": 91.2}
        ],
        "mapping": {"category": ["m"], "value": ["v"]}
    });
    assert_eq!(
        visuals::validate_and_normalize_visual_spec(&highlight_row, Some(prose)),
        Err("unknown_row_key")
    );

    let ungrounded = json!({
        "visual": "bar",
        "title": "Model scores",
        "fields": [
            {"name": "m", "label": "Model", "type": "string", "role": "dimension"},
            {"name": "v", "label": "Score", "type": "percent", "role": "measure"}
        ],
        "rows": [{"m": "Alpha", "v": 98.5}, {"m": "Beta", "v": 77.7}],
        "mapping": {"category": ["m"], "value": ["v"]}
    });
    assert_eq!(
        visuals::validate_and_normalize_visual_spec(&ungrounded, Some(prose)),
        Err("ungrounded_number")
    );
    // Binary attachment (no local UTF-8 source text) still passes structural checks.
    assert!(visuals::validate_and_normalize_visual_spec(&ungrounded, None).is_ok());

    let url_row = json!({
        "visual": "bar",
        "title": "Model scores",
        "fields": [
            {"name": "m", "label": "Model", "type": "string", "role": "dimension"},
            {"name": "v", "label": "Score", "type": "percent", "role": "measure"}
        ],
        "rows": [
            {"m": "https://evil.example/a", "v": 98.5},
            {"m": "Beta", "v": 91.2}
        ],
        "mapping": {"category": ["m"], "value": ["v"]}
    });
    assert_eq!(
        visuals::validate_and_normalize_visual_spec(&url_row, None),
        Err("row_url_forbidden")
    );

    let negative_donut = json!({
        "visual": "donut",
        "title": "Negative slice",
        "fields": [
            {"name": "m", "label": "Model", "type": "string", "role": "dimension"},
            {"name": "v", "label": "Delta", "type": "float", "role": "measure"}
        ],
        "rows": [{"m": "Alpha", "v": 10.0}, {"m": "Beta", "v": -2.0}],
        "mapping": {"category": ["m"], "value": ["v"]}
    });
    assert_eq!(
        visuals::validate_and_normalize_visual_spec(&negative_donut, None),
        Err("negative_donut_value")
    );

    let cyclic_dag = json!({
        "visual": "layeredDag",
        "title": "Cyclic pipeline",
        "fields": [
            {"name": "src", "label": "From", "type": "string", "role": "dimension"},
            {"name": "dst", "label": "To", "type": "string", "role": "dimension"}
        ],
        "rows": [
            {"src": "A", "dst": "B"},
            {"src": "B", "dst": "A"}
        ],
        "mapping": {"source": ["src"], "target": ["dst"]}
    });
    assert_eq!(
        visuals::validate_and_normalize_visual_spec(&cyclic_dag, None),
        Err("dag_cycle")
    );
    // Flowchart permits cycles across distinct nodes, still rejects self-loops.
    let mut flowchart = cyclic_dag;
    flowchart["visual"] = json!("flowchart");
    assert!(visuals::validate_and_normalize_visual_spec(&flowchart, None).is_ok());
}

#[test]
fn deterministic_grounded_source_synthesis_covers_line_hbar_grouped_bar_table_and_dag() {
    // 1. 6-row Portuguese monthly CSV: targeted measure selects `line`, mixed-unit general prompt selects `table`.
    let monthly_csv = "Mês,Receita (R$ mil),Clientes,Margem (%)\nJaneiro,120,450,22.5%\nFevereiro,135,480,23.1%\nMarço,150,510,24.0%\nAbril,142,495,22.8%\nMaio,168,540,25.4%\nJunho,190,600,26.2%\n";
    let csv_source = GroundedSource::from_table_text("csv-1", monthly_csv.as_bytes()).unwrap();
    let line_spec = visuals::synthesize_visual_spec_from_grounded_source_with_text(
        &csv_source,
        "Qual foi o mês com a maior receita em mil reais conforme os dados fornecidos?",
        &["Janeiro".into(), "Junho".into()],
        Some(monthly_csv),
    )
    .unwrap();
    assert_eq!(line_spec["visual"], "line");
    assert_eq!(line_spec["fields"].as_array().unwrap().len(), 2);
    assert_eq!(line_spec["rows"].as_array().unwrap().len(), 6);
    assert_eq!(line_spec["rows"][5][line_spec["mapping"]["values"][0].as_str().unwrap()], 190);

    let table_spec = visuals::synthesize_visual_spec_from_grounded_source_with_text(
        &csv_source,
        "Qual mês apresenta o melhor equilíbrio geral nos indicadores mensais?",
        &["Maio".into(), "Junho".into()],
        Some(monthly_csv),
    )
    .unwrap();
    assert_eq!(table_spec["visual"], "table");
    assert_eq!(table_spec["fields"].as_array().unwrap().len(), 4);

    // 2. Multi-table Markdown document with headings and bold headers.
    let regional_md = "# Relatório Anual\n\n## Desempenho por Região\n\n| **Região** | **Receita (R$ mil)** | **Meta (R$ mil)** |\n| --- | ---: | ---: |\n| Norte | 120 | 110 |\n| Sul | 240 | 220 |\n| Sudeste | 410 | 400 |\n\n## SLA por Canal\n\n| Canal | SLA (%) |\n| --- | ---: |\n| Chat | 98.5% |\n| Email | 94.0% |\n| Telefone | 91.2% |\n";
    let md_tables = GroundedSource::all_from_table_text("md-1", regional_md.as_bytes());
    assert_eq!(md_tables.len(), 2);
    assert_eq!(md_tables[0].context["title"], "Desempenho por Região");
    assert_eq!(md_tables[1].context["title"], "SLA por Canal");

    // Prompt comparing both compatible-scale USD/R$ mil measures -> groupedBar on table 1.
    let grouped_spec = visuals::synthesize_visual_spec_for_question(
        &md_tables,
        "Em qual região a diferença entre desempenho e objetivo foi maior?",
        "Desempenho por Região",
        &["Norte".into(), "Sul".into(), "Sudeste".into()],
        Some(regional_md),
    )
    .unwrap();
    assert_eq!(grouped_spec["visual"], "groupedBar");
    assert_eq!(grouped_spec["title"], "Desempenho por Região");
    assert_eq!(grouped_spec["mapping"]["values"].as_array().unwrap().len(), 2);

    // Prompt mentioning SLA/Chat -> selects table 2 as hbar!
    let sla_spec = visuals::synthesize_visual_spec_for_question(
        &md_tables,
        "Qual canal teve o maior SLA?",
        "SLA por Canal",
        &["Chat".into(), "Email".into(), "Telefone".into()],
        Some(regional_md),
    )
    .unwrap();
    assert_eq!(sla_spec["visual"], "hbar");
    assert_eq!(sla_spec["title"], "SLA por Canal");
    assert_eq!(sla_spec["rows"].as_array().unwrap().len(), 3);

    // 3. Directed relation table -> layeredDag.
    let dag_csv = "source,target,relation\nIngest,Validate,checks\nValidate,Persist,stores\n";
    let dag_source = GroundedSource::from_table_text("dag-1", dag_csv.as_bytes()).unwrap();
    let dag_spec = visuals::synthesize_visual_spec_from_grounded_source(
        &dag_source,
        "Which stage follows Validate?",
        &["Ingest".into(), "Persist".into()],
    )
    .unwrap();
    assert_eq!(dag_spec["visual"], "layeredDag");
    assert_eq!(dag_spec["rows"].as_array().unwrap().len(), 2);

    // 4. Citation sanitization replaces leaked internal hashes cleanly.
    assert_eq!(
        visuals::sanitize_citation_ref(
            "cert-visual-v1:fcabb5a5b42f7572f40c20fd84efa1d00aeb7b3245393e1b8b51d9c066723082",
            "indicadores_mensais.csv"
        ),
        "indicadores_mensais.csv"
    );
    assert_eq!(
        visuals::sanitize_citation_ref("Tabela 1 - Desempenho por Região", "desempenho_regional.md"),
        "Tabela 1 - Desempenho por Região"
    );
}
