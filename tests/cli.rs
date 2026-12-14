#![cfg(not(target_arch = "wasm32"))]
//! Integration tests for the command-line interface.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use spectral_matcher::{
    ComputeParams, ConsensusArtifact, LibrarySearchParams, ParseStats, SearchArtifact,
    SearchArtifactHit, SearchArtifactResult, SearchQueryKey, SimilarityMetric, SpectrumMetadata,
};

/// Creates a unique temporary directory for a test case.
fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock drift")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("spectral_matcher_{label}_{nanos}"));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

/// Writes a UTF-8 text fixture to disk.
fn write_file(path: &PathBuf, contents: &str) {
    fs::write(path, contents).expect("write file");
}

const STRUCTURE_HEADER: &str =
    "mappingFeatureId\tstructurePerIdRank\tCSI:FingerIDScore\tInChIkey2D\tformulaId\tname\n";

fn sirius_directory() -> tempfile::TempDir {
    let mut builder = tempfile::Builder::new();
    builder.prefix("sirius-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// Reads the small JSON artifact produced from at most two fixture candidates.
fn sirius_fixture_artifact(path: &std::path::Path) -> serde_json::Value {
    use std::io::Read;

    const MAX_BYTES: u16 = 4096;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .unwrap()
        .take(u64::from(MAX_BYTES) + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    assert!(
        bytes.len() <= usize::from(MAX_BYTES),
        "oversized fixture output"
    );
    serde_json::from_slice(&bytes).unwrap()
}

fn sirius_import(directory: &std::path::Path, submitted: &str, rows: &str) -> std::process::Output {
    fs::write(directory.join("submitted.tsv"), submitted).unwrap();
    fs::write(directory.join("structures.tsv"), rows).unwrap();
    fs::write(
        directory.join("config.toml"),
        "output_dir = 'out'\n[[jobs]]\nname = 'sample'\nsubmitted_features_tsv = 'submitted.tsv'\nstructures_tsv = 'structures.tsv'\n",
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .current_dir(directory)
        .args(["import-sirius", "--config", "config.toml"])
        .output()
        .unwrap()
}

#[test]
fn sirius_import_preserves_all_candidates_by_exact_submission_id() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    let rows = format!(
        "{STRUCTURE_HEADER}007\t1\t-3.500\tAAAAAAAAAAAAAA\t11\tfirst\n007\t2\t-3.750\tBBBBBBBBBBBBBB\t11\tsecond\n"
    );
    let result = sirius_import(directory, "mappingFeatureId\n007\n7\n", &rows);
    assert!(result.status.success(), "{result:?}");
    let artifact = sirius_fixture_artifact(&directory.join("out/sample/candidates.json"));
    assert_eq!(
        artifact,
        serde_json::json!({"features": {
            "007": [
                {"structurePerIdRank": 1, "CSI:FingerIDScore": "-3.500", "InChIkey2D": "AAAAAAAAAAAAAA", "formulaId": "11"},
                {"structurePerIdRank": 2, "CSI:FingerIDScore": "-3.750", "InChIkey2D": "BBBBBBBBBBBBBB", "formulaId": "11"}
            ],
            "7": []
        }})
    );
}

#[test]
fn sirius_import_distinguishes_empty_summary_from_missing_summary() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    let result = sirius_import(directory, "mappingFeatureId\n007\n", STRUCTURE_HEADER);
    assert!(result.status.success(), "{result:?}");
    let output = directory.join("out/sample/candidates.json");
    let artifact = sirius_fixture_artifact(&output);
    assert_eq!(artifact, serde_json::json!({"features": {"007": []}}));

    fs::remove_file(output).unwrap();
    fs::remove_file(directory.join("structures.tsv")).unwrap();
    let missing = Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .current_dir(directory)
        .args(["import-sirius", "--config", "config.toml"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("structures.tsv"));
    assert!(!directory.join("out/sample/candidates.json").exists());
}

#[test]
fn sirius_import_retains_ties_formula_hypotheses_and_source_order() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    let rows = "formulaId\tInChIkey2D\tmappingFeatureId\tCSI:FingerIDScore\tstructurePerIdRank\n0012\tAAAAAAAAAAAAAA\t 007\t-3.500\t4\n0011\tAAAAAAAAAAAAAA\t 007\t-3.500\t2\n";
    let result = sirius_import(directory, "mappingFeatureId\n 007\n", rows);
    assert!(result.status.success(), "{result:?}");
    let artifact = sirius_fixture_artifact(&directory.join("out/sample/candidates.json"));
    assert_eq!(
        artifact["features"][" 007"],
        serde_json::json!([
            {"structurePerIdRank": 4, "CSI:FingerIDScore": "-3.500", "InChIkey2D": "AAAAAAAAAAAAAA", "formulaId": "0012"},
            {"structurePerIdRank": 2, "CSI:FingerIDScore": "-3.500", "InChIkey2D": "AAAAAAAAAAAAAA", "formulaId": "0011"}
        ])
    );
}

#[test]
fn sirius_import_rejects_ambiguous_or_unknown_identifiers_and_invalid_headers() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    for (submitted, candidate, expected) in [
        (
            "007\n007\n",
            "007",
            "row 3: duplicate submitted mappingFeatureId",
        ),
        ("007\n", "7", "row 2: unsubmitted mappingFeatureId \"7\""),
        ("007\n", "", "row 2: blank mappingFeatureId"),
        ("007\n", "  ", "row 2: blank mappingFeatureId"),
    ] {
        let rows = format!("{STRUCTURE_HEADER}{candidate}\t1\t-3.500\tAAAAAAAAAAAAAA\t11\tfirst\n");
        let result = sirius_import(directory, &format!("mappingFeatureId\n{submitted}"), &rows);
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(expected),
            "{result:?}"
        );
    }
    let result = sirius_import(directory, "mappingFeatureId\n007\n", "mappingFeatureId\n");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("missing structurePerIdRank column"));
    assert!(!directory.join("out/sample/candidates.json").exists());
}

#[test]
fn sirius_import_keeps_candidates_after_a_literal_quotation_mark() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    let rows = format!(
        "{STRUCTURE_HEADER}007\t1\t-3.500\tAAAAAAAAAAAAAA\t11\t\"Literal opening quote\n007\t2\t-3.750\tBBBBBBBBBBBBBB\t11\tLiteral closing quote\"\n"
    );
    let result = sirius_import(directory, "mappingFeatureId\n007\n", &rows);
    assert!(result.status.success(), "{result:?}");
    let artifact = sirius_fixture_artifact(&directory.join("out/sample/candidates.json"));
    assert_eq!(
        artifact,
        serde_json::json!({"features": {"007": [
            {"structurePerIdRank": 1, "CSI:FingerIDScore": "-3.500", "InChIkey2D": "AAAAAAAAAAAAAA", "formulaId": "11"},
            {"structurePerIdRank": 2, "CSI:FingerIDScore": "-3.750", "InChIkey2D": "BBBBBBBBBBBBBB", "formulaId": "11"}
        ]}})
    );
}

#[test]
fn sirius_import_reads_a_quote_strings_export_without_escaped_quotation_marks() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    let rows = "\"mappingFeatureId\"\t\"structurePerIdRank\"\t\"CSI:FingerIDScore\"\t\"InChIkey2D\"\t\"formulaId\"\t\"name\"\n\"007\"\t1\t-3.500\t\"AAAAAAAAAAAAAA\"\t\"11\"\t\"Literal closing quote\"\"\n\"007\"\t2\t-3.750\t\"BBBBBBBBBBBBBB\"\t\"11\"\t\"\"Literal opening quote\"\n";
    let result = sirius_import(directory, "mappingFeatureId\n007\n", rows);
    assert!(result.status.success(), "{result:?}");
    let artifact = sirius_fixture_artifact(&directory.join("out/sample/candidates.json"));
    assert_eq!(
        artifact,
        serde_json::json!({"features": {"007": [
            {"structurePerIdRank": 1, "CSI:FingerIDScore": "-3.500", "InChIkey2D": "AAAAAAAAAAAAAA", "formulaId": "11"},
            {"structurePerIdRank": 2, "CSI:FingerIDScore": "-3.750", "InChIkey2D": "BBBBBBBBBBBBBB", "formulaId": "11"}
        ]}})
    );
}

#[test]
fn sirius_import_rejects_a_text_value_containing_a_tab() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    let rows = format!("{STRUCTURE_HEADER}007\t1\t-3.500\tAAAAAAAAAAAAAA\t11\t\"with\ttab\"\n");
    let result = sirius_import(directory, "mappingFeatureId\n007\n", &rows);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("structures.tsv"));
    assert!(!directory.join("out/sample/candidates.json").exists());
}

#[test]
fn sirius_import_rejects_submitted_ids_merged_by_a_quotation_mark() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    let result = sirius_import(directory, "mappingFeatureId\n\"1\n2\n3\n", STRUCTURE_HEADER);
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("row 2: mappingFeatureId contains a line break"),
        "{result:?}"
    );
    assert!(!directory.join("out/sample/candidates.json").exists());
}

const RANK_LOTUS: &str = concat!(
    "structure_inchikey,structure_wikidata,organism_wikidata,organism_name,reference_wikidata,reference_doi,organism_taxonomy_01domain,organism_taxonomy_02kingdom,organism_taxonomy_03phylum,organism_taxonomy_04class,organism_taxonomy_05order,organism_taxonomy_06family,organism_taxonomy_07tribe,organism_taxonomy_08genus,organism_taxonomy_09species,organism_taxonomy_10varietas\n",
    "BBBBBBBBBBBBBB-UHFFFAOYSA-N,http://www.wikidata.org/entity/Q20,http://www.wikidata.org/entity/Q2,Panax ginseng,http://www.wikidata.org/entity/Q30,10.1000/order,Eukaryota,Archaeplastida,Streptophyta,Magnoliopsida,Apiales,Araliaceae,NA,Panax,Panax ginseng,NA\n",
    "BBBBBBBBBBBBBB-UHFFFAOYSA-N,http://www.wikidata.org/entity/Q20,http://www.wikidata.org/entity/Q1,Withania somnifera,http://www.wikidata.org/entity/Q31,10.1000/species,Eukaryota,Archaeplastida,Streptophyta,Magnoliopsida,Solanales,Solanaceae,NA,Withania,Withania somnifera,NA\n",
    "CCCCCCCCCCCCCC-UHFFFAOYSA-N,http://www.wikidata.org/entity/Q21,http://www.wikidata.org/entity/Q3,Withania coagulans,NA,NA,Eukaryota,Archaeplastida,Streptophyta,Magnoliopsida,Solanales,Solanaceae,NA,Withania,Withania coagulans,NA\n",
    "DDDDDDDDDDDDDD-UHFFFAOYSA-N,http://www.wikidata.org/entity/Q22,http://www.wikidata.org/entity/Q4,Streptomyces griseus,NA,NA,Bacteria,NA,Actinomycetota,Actinomycetes,Kitasatosporales,Streptomycetaceae,NA,Streptomyces,Streptomyces griseus,NA\n",
);

/// Native artifact whose rows are deliberately stored out of rank order.
fn rank_candidates() -> serde_json::Value {
    serde_json::json!({"features": {
        "007": [
            {"structurePerIdRank": 1, "CSI:FingerIDScore": "-10", "InChIkey2D": "AAAAAAAAAAAAAA", "formulaId": "11"},
            {"structurePerIdRank": 3, "CSI:FingerIDScore": "-8e1", "InChIkey2D": "CCCCCCCCCCCCCC", "formulaId": "12"},
            {"structurePerIdRank": 2, "CSI:FingerIDScore": "-80", "InChIkey2D": "BBBBBBBBBBBBBB", "formulaId": "12"}
        ],
        "7": []
    }})
}

fn rank_sirius(
    directory: &std::path::Path,
    candidates: &serde_json::Value,
    source_taxa: &str,
) -> std::process::Output {
    fs::write(directory.join("candidates.json"), candidates.to_string()).unwrap();
    fs::write(directory.join("lotus.csv"), RANK_LOTUS).unwrap();
    fs::write(directory.join("source_taxa.tsv"), source_taxa).unwrap();
    fs::write(
        directory.join("rank.toml"),
        "candidates_json = 'candidates.json'\nlotus_csv = 'lotus.csv'\nsource_taxa_tsv = 'source_taxa.tsv'\noutput_json = 'out/ranked.json'\n",
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .current_dir(directory)
        .args(["rank-sirius", "--config", "rank.toml"])
        .output()
        .unwrap()
}

#[test]
fn rank_sirius_promotes_lotus_occurrences_and_keeps_native_rows() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    let candidates = rank_candidates();
    let result = rank_sirius(
        directory,
        &candidates,
        "mappingFeatureId\tsource_taxon\n007\tWithania somnifera\n",
    );
    assert!(result.status.success(), "{result:?}");
    let ranked = sirius_fixture_artifact(&directory.join("out/ranked.json"));
    assert_eq!(ranked["features"], candidates["features"]);
    assert_eq!(
        ranked["lotus_order"],
        serde_json::json!({
            "007": [
                {
                    "row": 2, "structurePerIdRank": 2, "rank_term": 0.0, "taxonomic_bonus": 9, "combined_score": 9.0,
                    "matched_shared_rank": "species",
                    "matched_organism_name": "Withania somnifera",
                    "matched_organism_wikidata": "http://www.wikidata.org/entity/Q1",
                    "matched_lotus_inchikey": "BBBBBBBBBBBBBB-UHFFFAOYSA-N",
                    "matched_lotus_structure_wikidata": "http://www.wikidata.org/entity/Q20",
                    "matched_lotus_reference_wikidata": "http://www.wikidata.org/entity/Q31",
                    "matched_lotus_reference_doi": "10.1000/species"
                },
                {
                    "row": 1, "structurePerIdRank": 3, "rank_term": 0.0, "taxonomic_bonus": 8, "combined_score": 8.0,
                    "matched_shared_rank": "genus",
                    "matched_organism_name": "Withania coagulans",
                    "matched_organism_wikidata": "http://www.wikidata.org/entity/Q3",
                    "matched_lotus_inchikey": "CCCCCCCCCCCCCC-UHFFFAOYSA-N",
                    "matched_lotus_structure_wikidata": "http://www.wikidata.org/entity/Q21",
                    "matched_lotus_reference_wikidata": null,
                    "matched_lotus_reference_doi": null
                },
                {
                    "row": 0, "structurePerIdRank": 1, "rank_term": 0.5, "taxonomic_bonus": 0, "combined_score": 0.5,
                    "matched_shared_rank": null,
                    "matched_organism_name": null,
                    "matched_organism_wikidata": null,
                    "matched_lotus_inchikey": null,
                    "matched_lotus_structure_wikidata": null,
                    "matched_lotus_reference_wikidata": null,
                    "matched_lotus_reference_doi": null
                }
            ],
            "7": []
        })
    );
}

#[test]
fn rank_sirius_without_source_assertion_keeps_native_order() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    let candidates = rank_candidates();
    let result = rank_sirius(directory, &candidates, "mappingFeatureId\tsource_taxon\n");
    assert!(result.status.success(), "{result:?}");
    let ranked = sirius_fixture_artifact(&directory.join("out/ranked.json"));
    assert_eq!(ranked["features"], candidates["features"]);
    let order: Vec<_> = ranked["lotus_order"]["007"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            assert!(entry["matched_organism_name"].is_null(), "{entry}");
            (
                entry["row"].as_u64().unwrap(),
                entry["structurePerIdRank"].as_u64().unwrap(),
                entry["rank_term"].as_f64().unwrap(),
                entry["taxonomic_bonus"].as_u64().unwrap(),
                entry["combined_score"].as_f64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        order,
        [
            (0, 1, 0.5, 0, 0.5),
            (2, 2, 0.0, 0, 0.0),
            (1, 3, 0.0, 0, 0.0)
        ]
    );
    assert_eq!(ranked["lotus_order"]["7"], serde_json::json!([]));
}

#[test]
fn rank_sirius_reports_an_unrelated_occurrence_without_a_bonus() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    let candidates = serde_json::json!({"features": {"8": [
        {"structurePerIdRank": 1, "CSI:FingerIDScore": "-10", "InChIkey2D": "BBBBBBBBBBBBBB", "formulaId": "11"}
    ]}});
    let result = rank_sirius(
        directory,
        &candidates,
        "mappingFeatureId\tsource_taxon\n8\tStreptomyces griseus\n",
    );
    assert!(result.status.success(), "{result:?}");
    let ranked = sirius_fixture_artifact(&directory.join("out/ranked.json"));
    let entry = &ranked["lotus_order"]["8"][0];
    assert_eq!(entry["taxonomic_bonus"], 0);
    assert_eq!(entry["combined_score"], 0.0);
    assert!(entry["matched_shared_rank"].is_null(), "{entry}");
    assert!(entry["matched_organism_name"].is_string(), "{entry}");
}

#[test]
fn rank_sirius_rejects_invalid_inputs_without_output() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    let output = directory.join("out/ranked.json");
    let candidates = rank_candidates();
    for (source_taxa, expected) in [
        (
            "07\tWithania somnifera\n",
            "row 2: unknown mappingFeatureId \"07\"",
        ),
        (
            "007\tWithania somnifera\n007\tWithania\n",
            "row 3: duplicate mappingFeatureId \"007\"",
        ),
        (
            "007\tWithania somnifer\n",
            "row 2: source_taxon \"Withania somnifer\" not found in LOTUS",
        ),
        ("007\t\n", "row 2: blank source_taxon"),
        (
            "007\t\"Withania somnifera\n7\tWithania\n",
            "row 2: a value contains a line break, which an unescaped quotation mark causes",
        ),
    ] {
        let result = rank_sirius(
            directory,
            &candidates,
            &format!("mappingFeatureId\tsource_taxon\n{source_taxa}"),
        );
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(expected),
            "{result:?}"
        );
        assert!(!output.exists());
    }
    let result = rank_sirius(directory, &candidates, "mappingFeatureId\ttaxon\n");
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("expected mappingFeatureId and source_taxon columns"),
        "{result:?}"
    );
    assert!(!output.exists());

    let assertion = "mappingFeatureId\tsource_taxon\n007\tWithania somnifera\n";
    for (scores, expected) in [
        (
            ["-10", "-80", "-1e1"],
            "feature \"007\": CSI:FingerIDScore \"-1e1\" at structurePerIdRank 3 repeats an earlier score group",
        ),
        (
            ["-10", "abc", "-80"],
            "feature \"007\": invalid CSI:FingerIDScore \"abc\"",
        ),
    ] {
        let rows: Vec<_> = scores
            .iter()
            .zip(1..)
            .map(|(score, rank)| {
                serde_json::json!({"structurePerIdRank": rank, "CSI:FingerIDScore": score, "InChIkey2D": "AAAAAAAAAAAAAA", "formulaId": "11"})
            })
            .collect();
        let result = rank_sirius(
            directory,
            &serde_json::json!({"features": {"007": rows}}),
            assertion,
        );
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(expected),
            "{result:?}"
        );
        assert!(!output.exists());
    }

    let mut reranked = candidates.clone();
    reranked["lotus_order"] = serde_json::json!({});
    for malformed in [
        serde_json::json!({"features": {"007": [{"structurePerIdRank": 1}]}}),
        reranked,
    ] {
        let result = rank_sirius(directory, &malformed, assertion);
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("candidates.json"),
            "{result:?}"
        );
        assert!(!output.exists());
    }

    assert!(
        rank_sirius(directory, &candidates, assertion)
            .status
            .success()
    );
    fs::remove_file(&output).unwrap();
    fs::remove_file(directory.join("lotus.csv")).unwrap();
    let missing = Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .current_dir(directory)
        .args(["rank-sirius", "--config", "rank.toml"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("lotus.csv"));
    assert!(!output.exists());
}

/// Ranks `rank_candidates` with sample sources from a Picoto bundle of Panax, Withania and QC acquisitions.
fn rank_sirius_from_bundle(
    directory: &std::path::Path,
    matrix_rows: &str,
    extra: &str,
) -> std::process::Output {
    fs::write(
        directory.join("candidates.json"),
        rank_candidates().to_string(),
    )
    .unwrap();
    fs::write(directory.join("lotus.csv"), RANK_LOTUS).unwrap();
    write_picoto_bundle(
        directory,
        &format!("batch_feature_id\tmz\taligned_rt_seconds\tarea.p\tarea.q\tarea.w\n{matrix_rows}"),
        r#"{"batch_digest": "digest", "sources": [{"acquisition_id": "p", "filename": "p.mzML", "sample_type": "sample"}, {"acquisition_id": "q", "filename": "q.mzML", "sample_type": "QC"}, {"acquisition_id": "w", "filename": "w.mzML", "sample_type": "sample"}]}"#,
    );
    fs::write(
        directory.join("metadata.tsv"),
        "filename\tsample_type\tsource_taxon\np.mzML\tsample\tPanax ginseng\nq.mzML\tQC\tNA\nw.mzML\tsample\tWithania somnifera\n",
    )
    .unwrap();
    fs::write(
        directory.join("rank.toml"),
        format!("candidates_json = 'candidates.json'\nlotus_csv = 'lotus.csv'\npicoto_bundle = 'bundle'\nsample_metadata_csv = 'metadata.tsv'\ntaxon_column = 'source_taxon'\noutput_json = 'out/ranked.json'\n{extra}"),
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .current_dir(directory)
        .args(["rank-sirius", "--config", "rank.toml"])
        .output()
        .unwrap()
}

#[test]
fn rank_sirius_takes_the_best_occurrence_across_the_bundle_samples_of_a_feature() {
    for (rows, expected) in [
        ("007\t1\t1\t5\t\t3\n", [(2, 9), (1, 8), (0, 0)]),
        ("007\t1\t1\t5\t7\t\n", [(2, 9), (1, 4), (0, 0)]),
        ("007\t1\t1\t\t7\t\n", [(0, 0), (2, 0), (1, 0)]),
    ] {
        let scratch = sirius_directory();
        let directory = scratch.path();
        let result = rank_sirius_from_bundle(directory, rows, "");
        assert!(result.status.success(), "{result:?}");
        let ranked = sirius_fixture_artifact(&directory.join("out/ranked.json"));
        let order: Vec<_> = ranked["lotus_order"]["007"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                (
                    entry["row"].as_u64().unwrap(),
                    entry["taxonomic_bonus"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(order, expected, "{rows:?}");
        assert_eq!(ranked["lotus_order"]["7"], serde_json::json!([]));
        assert_eq!(
            ranked["picoto_bundle"],
            serde_json::json!({"path": "bundle", "batch_digest": "digest", "unresolved_taxa": []})
        );
    }
}

#[test]
fn rank_sirius_takes_either_a_source_table_or_a_picoto_bundle() {
    let scratch = sirius_directory();
    let directory = scratch.path();
    fs::write(
        directory.join("source_taxa.tsv"),
        "mappingFeatureId\tsource_taxon\n",
    )
    .unwrap();
    let result = rank_sirius_from_bundle(
        directory,
        "007\t1\t1\t5\t\t3\n",
        "source_taxa_tsv = 'source_taxa.tsv'\n",
    );
    assert!(!result.status.success());
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("give either source_taxa_tsv, or picoto_bundle with sample_metadata_csv"),
        "{result:?}"
    );
    assert!(!directory.join("out/ranked.json").exists());
}

/// Produces a tiny one-spectrum MGF payload for CLI fixture generation.
fn sample_mgf(name: &str) -> String {
    format!(
        "BEGIN IONS\nNAME={name}\nFEATURE_ID={name}\nPEPMASS=100.0\n10 100\n20 80\n30 50\nEND IONS\n"
    )
}

/// Writes a minimal search artifact fixture for consensus CLI tests.
fn write_search_artifact(
    path: &PathBuf,
    library_source_label: &str,
    library_spectra: Vec<SpectrumMetadata>,
    hits: Vec<SearchArtifactHit>,
) {
    let queries = vec![SpectrumMetadata {
        id: 0,
        spectrum_id: "feature_0".to_string(),
        label: "query_0".to_string(),
        raw_name: "query_0".to_string(),
        feature_id: Some("feature_0".to_string()),
        scans: Some("scan_0".to_string()),
        filename: None,
        source_scan_usi: None,
        featurelist_feature_id: None,
        headers: BTreeMap::new(),
        precursor_mz: 100.0,
        num_peaks: 3,
    }];
    let artifact = SearchArtifact {
        query_source_label: "query.mgf".to_string(),
        library_source_label: library_source_label.to_string(),
        query_stats: ParseStats::default(),
        library_stats: ParseStats::default(),
        search: LibrarySearchParams {
            compute: ComputeParams {
                metric: SimilarityMetric::LinearCosine,
                fragment_mz_tolerance: 0.2,
                mz_power: 0.0,
                intensity_power: 1.0,
                top_n_peaks: None,
            },
            precursor_mz_tolerance: 0.01,
            min_matched_peaks: 3,
            min_similarity_threshold: 0.7,
            top_n: 20,
        },
        taxonomy: None,
        picoto_bundle: None,
        query_key: SearchQueryKey::FeatureId,
        query_spectra: queries,
        library_spectra,
        result: SearchArtifactResult {
            hits,
            query_count: 1,
            library_count: 2,
            metric: SimilarityMetric::LinearCosine,
            taxonomic_reranking_applied: true,
            taxonomic_query: Some("Withania somnifera".to_string()),
        },
        tsv: String::new(),
    };
    write_file(
        path,
        &serde_json::to_string_pretty(&artifact).expect("serialize search artifact"),
    );
}

/// Builds minimal library metadata used in search-artifact fixtures.
fn library_meta(id: usize, raw_name: &str, inchikey: &str) -> SpectrumMetadata {
    let mut headers = BTreeMap::new();
    headers.insert("INCHIKEY".to_string(), inchikey.to_string());
    SpectrumMetadata {
        id,
        spectrum_id: format!("feature_{id}"),
        label: raw_name.to_string(),
        raw_name: raw_name.to_string(),
        feature_id: None,
        scans: None,
        filename: None,
        source_scan_usi: None,
        featurelist_feature_id: None,
        headers,
        precursor_mz: 200.0 + f64::from(u32::try_from(id).expect("fixture id fits u32")),
        num_peaks: 5,
    }
}

/// Ensures the curated database registry is exposed through the CLI.
#[test]
fn db_list_cli_lists_seeded_databases() {
    let output = Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .arg("db")
        .arg("list")
        .output()
        .expect("run db list cli");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    assert!(stdout.contains("Available spectral databases:"));
    assert!(stdout.contains("all_gnps_no_propogated"));
    assert!(stdout.contains("all_gnps_no_propogated_matchms"));
    assert!(stdout.contains("isdb_lotus_pos_energysum"));
}

/// Ensures the CLI advertises the supported spectral similarity metrics.
#[test]
fn metrics_cli_lists_available_metrics() {
    let output = Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .arg("metrics")
        .output()
        .expect("run metrics cli");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    assert!(stdout.contains("Available similarity metrics:"));
    assert!(stdout.contains("HungarianCosine (default)"));
    assert!(stdout.contains("ModifiedHungarianCosine"));
    assert!(stdout.contains("LinearEntropyWeighted"));
}

/// Verifies that the search command can write both JSON and TSV outputs.
#[test]
fn search_cli_writes_json_and_optional_tsv() {
    let dir = temp_dir("search_json_tsv");
    let query = dir.join("query.mgf");
    let library = dir.join("library.mgf");
    let config = dir.join("config.toml");
    let output_root = dir.join("out");
    let output_json = output_root.join("test/search.json");
    let output_tsv = output_root.join("test/search.tsv");
    write_file(&query, &sample_mgf("query"));
    write_file(&library, &sample_mgf("library"));
    write_file(
        &config,
        &format!(
            r#"
output_dir = "{}"

[[jobs]]
name = "test"
query_mgf = "{}"
library_mgf = "{}"

[jobs.parse]
identifier = "NAME"
min_peaks = 1
max_peaks = 1000

[jobs.search]
metric = "LinearCosine"
precursor_mz_tolerance = 1.0
fragment_mz_tolerance = 0.2
mz_power = 0.0
intensity_power = 1.0
top_n_peaks = 3
min_matched_peaks = 1
min_similarity_threshold = 0.0
top_n = 1
"#,
            output_root.display(),
            query.display(),
            library.display(),
        ),
    );

    let output = Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .arg("search")
        .arg("--config")
        .arg(&config)
        .output()
        .expect("run cli");
    assert!(output.status.success(), "{output:?}");

    let json = fs::read_to_string(output_json).expect("json output");
    let tsv = fs::read_to_string(output_tsv).expect("tsv output");
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid json");
    assert_eq!(parsed["result"]["hits"].as_array().map(Vec::len), Some(1));
    assert!(tsv.starts_with("query_export_key\tquery_key_mode"));
    let _ = fs::remove_dir_all(dir);
}

/// Verifies that batch configs execute every declared search job.
#[test]
fn search_cli_runs_multiple_jobs() {
    let dir = temp_dir("search_batch");
    let query = dir.join("query.mgf");
    let library = dir.join("library.mgf");
    let config = dir.join("config.toml");
    let output_one = dir.join("out/one.json");
    let output_two = dir.join("out/two.json");
    write_file(&query, &sample_mgf("query"));
    write_file(&library, &sample_mgf("library"));
    write_file(
        &config,
        &format!(
            r#"
[[jobs]]
name = "one"
query_mgf = "{}"
library_mgf = "{}"
output_json = "{}"

[jobs.parse]
min_peaks = 1
max_peaks = 1000

[jobs.search]
metric = "LinearCosine"
precursor_mz_tolerance = 1.0
fragment_mz_tolerance = 0.2
mz_power = 0.0
intensity_power = 1.0
top_n_peaks = 3
min_matched_peaks = 1
min_similarity_threshold = 0.0
top_n = 1

[[jobs]]
name = "two"
query_mgf = "{}"
library_mgf = "{}"
output_json = "{}"

[jobs.parse]
min_peaks = 1
max_peaks = 1000

[jobs.search]
metric = "LinearCosine"
precursor_mz_tolerance = 1.0
fragment_mz_tolerance = 0.2
mz_power = 0.0
intensity_power = 1.0
top_n_peaks = 3
min_matched_peaks = 1
min_similarity_threshold = 0.0
top_n = 1
"#,
            query.display(),
            library.display(),
            output_one.display(),
            query.display(),
            library.display(),
            output_two.display(),
        ),
    );

    let output = Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .arg("search")
        .arg("--config")
        .arg(&config)
        .output()
        .expect("run cli");
    assert!(output.status.success(), "{output:?}");
    assert!(output_one.exists());
    assert!(output_two.exists());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn search_cli_applies_taxonomic_reranking_when_taxonomy_config_is_present() {
    let dir = temp_dir("search_taxonomy");
    let query = dir.join("query.mgf");
    let library = dir.join("library.mgf");
    let lotus = dir.join("lotus.csv");
    let config = dir.join("config.toml");
    let output_root = dir.join("out");
    let output_json = output_root.join("taxonomy/search.json");
    let output_tsv = output_root.join("taxonomy/search.tsv");
    write_file(
        &query,
        "BEGIN IONS\nNAME=q\nFEATURE_ID=1\nPEPMASS=100.0\n10 100\n20 80\n30 50\nEND IONS\n",
    );
    write_file(
        &library,
        concat!(
            "BEGIN IONS\nNAME=withania\nPEPMASS=100.0\n",
            "INCHIKEY=AAAAAAAAAAAAAA-111\n",
            "10 100\n21 80\n35 30\nEND IONS\n",
            "BEGIN IONS\nNAME=panax\nPEPMASS=100.0\n",
            "INCHIKEY=BBBBBBBBBBBBBB-222\n",
            "10 100\n20 80\n30 50\nEND IONS\n",
        ),
    );
    write_file(
        &lotus,
        concat!(
            "structure_inchikey,organism_wikidata,organism_name,organism_taxonomy_01domain,organism_taxonomy_02kingdom,organism_taxonomy_03phylum,organism_taxonomy_04class,organism_taxonomy_05order,organism_taxonomy_06family,organism_taxonomy_07tribe,organism_taxonomy_08genus,organism_taxonomy_09species,organism_taxonomy_10varietas\n",
            "\"AAAAAAAAAAAAAA-111\",http://www.wikidata.org/entity/Q1,\"Withania somnifera\",Eukaryota,Archaeplastida,Streptophyta,Magnoliopsida,Solanales,Solanaceae,NA,Withania,Withania somnifera,NA\n",
            "\"BBBBBBBBBBBBBB-222\",http://www.wikidata.org/entity/Q2,\"Panax ginseng\",Eukaryota,Archaeplastida,Streptophyta,Magnoliopsida,Apiales,Araliaceae,NA,Panax,Panax ginseng,NA\n",
        ),
    );
    write_file(
        &config,
        &format!(
            r#"
output_dir = "{}"

[[jobs]]
name = "taxonomy"
query_mgf = "{}"
library_mgf = "{}"

[jobs.parse]
identifier = "NAME"
min_peaks = 1
max_peaks = 1000

[jobs.search]
metric = "LinearCosine"
precursor_mz_tolerance = 0.1
fragment_mz_tolerance = 0.2
mz_power = 0.0
intensity_power = 1.0
top_n_peaks = 3
min_matched_peaks = 1
min_similarity_threshold = 0.0
top_n = 1

[jobs.taxonomy]
query = "Withania somnifera"
lotus_csv = "{}"
"#,
            output_root.display(),
            query.display(),
            library.display(),
            lotus.display(),
        ),
    );

    let output = Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .arg("search")
        .arg("--config")
        .arg(&config)
        .output()
        .expect("run cli");
    assert!(output.status.success(), "{output:?}");

    let json = fs::read_to_string(output_json).expect("json output");
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid json");
    assert_eq!(parsed["result"]["taxonomic_reranking_applied"], true);
    assert_eq!(parsed["result"]["taxonomic_query"], "Withania somnifera");
    assert_eq!(parsed["result"]["hits"][0]["library_index"], 0);
    assert_eq!(parsed["result"]["hits"][0]["taxonomic_score"], 9.0);

    let tsv = fs::read_to_string(output_tsv).expect("tsv output");
    let header = tsv.lines().next().expect("tsv header");
    assert!(header.contains("hit_taxonomic_score"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn search_cli_reranks_each_feature_using_its_positive_sample_contributors() {
    let dir = temp_dir("search_feature_taxonomy");
    let query = dir.join("query.mgf");
    let library = dir.join("library.mgf");
    let lotus = dir.join("lotus.csv");
    let quant = dir.join("quant.csv");
    let metadata = dir.join("metadata.csv");
    let config = dir.join("config.toml");
    let output_json = dir.join("search.json");
    write_file(
        &query,
        "BEGIN IONS\nFEATURE_ID=1\nPEPMASS=100\n10 100\n20 80\n30 50\nEND IONS\n\
         BEGIN IONS\nFEATURE_ID=2\nPEPMASS=100\n10 100\n20 80\n30 50\nEND IONS\n\
         BEGIN IONS\nFEATURE_ID=3\nPEPMASS=100\n10 100\n20 80\n30 50\nEND IONS\n\
         BEGIN IONS\nFEATURE_ID=4\nPEPMASS=100\n10 100\n20 80\n30 50\nEND IONS\n",
    );
    write_file(
        &library,
        "BEGIN IONS\nNAME=withania\nINCHIKEY=AAAAAAAAAAAAAA-111\nPEPMASS=100\n10 100\n21 80\n35 30\nEND IONS\n\
         BEGIN IONS\nNAME=panax\nINCHIKEY=BBBBBBBBBBBBBB-222\nPEPMASS=100\n10 100\n20 80\n30 50\nEND IONS\n",
    );
    write_file(
        &lotus,
        concat!(
            "structure_inchikey,organism_wikidata,organism_name,organism_taxonomy_01domain,organism_taxonomy_02kingdom,organism_taxonomy_03phylum,organism_taxonomy_04class,organism_taxonomy_05order,organism_taxonomy_06family,organism_taxonomy_07tribe,organism_taxonomy_08genus,organism_taxonomy_09species,organism_taxonomy_10varietas\n",
            "AAAAAAAAAAAAAA-111,Q1,Withania somnifera,Eukaryota,Archaeplastida,Streptophyta,Magnoliopsida,Solanales,Solanaceae,NA,Withania,Withania somnifera,NA\n",
            "BBBBBBBBBBBBBB-222,Q2,Panax ginseng,Eukaryota,Archaeplastida,Streptophyta,Magnoliopsida,Apiales,Araliaceae,NA,Panax,Panax ginseng,NA\n",
        ),
    );
    write_file(
        &metadata,
        "filename,sample_type,field_taxon_name_unified,ATTRIBUTE_col_genus,col_species\n\
         w.mzML,sample,Withania somnifera,Withania,Withania somnifera\n\
         p.mzML,sample,Unlisted Panax,Panax,\n\
         qc.mzML,QC,NA,NA,NA\n",
    );
    write_file(
        &quant,
        "row ID,row m/z,w.mzML Peak area,p.mzML Peak area,qc.mzML Peak area,\n\
         1,100,42,1,1000,\n\
         2,100,0,50,1000,\n\
         3,100,0,0,1000,\n",
    );
    write_file(
        &config,
        &format!(
            r#"[[jobs]]
query_mgf = "{}"
library_mgf = "{}"
output_json = "{}"

[jobs.parse]
identifier = "FEATURE_ID"
library_identifier = "INCHIKEY"
min_peaks = 1

[jobs.search]
metric = "LinearCosine"
precursor_mz_tolerance = 0.1
fragment_mz_tolerance = 0.2
mz_power = 0.0
intensity_power = 1.0
top_n_peaks = 3
min_matched_peaks = 1
min_similarity_threshold = 0.0
top_n = 1

[jobs.taxonomy]
lotus_csv = "{}"
feature_quant_csv = "{}"
sample_metadata_csv = "{}"
taxon_column = "field_taxon_name_unified"
"#,
            query.display(),
            library.display(),
            output_json.display(),
            lotus.display(),
            quant.display(),
            metadata.display(),
        ),
    );
    let output = Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .arg("search")
        .arg("--config")
        .arg(&config)
        .output()
        .expect("run cli");
    assert!(output.status.success(), "{output:?}");
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(output_json).expect("search JSON"))
            .expect("valid search JSON");
    let hits = parsed["result"]["hits"].as_array().expect("hits");
    assert_eq!(hits.len(), 4);
    assert_eq!(hits[0]["library_index"], 0);
    assert_eq!(hits[0]["taxonomic_score"], 9.0);
    assert_eq!(hits[1]["library_index"], 1);
    assert_eq!(hits[1]["taxonomic_score"], 8.0);
    assert_eq!(hits[2]["library_index"], 1);
    assert_eq!(hits[2]["taxonomic_score"], 0.0);
    assert_eq!(hits[3]["library_index"], 1);
    assert_eq!(hits[3]["taxonomic_score"], 0.0);
    let _ = fs::remove_dir_all(dir);
}

const LOTUS_HEADER: &str = "structure_inchikey,structure_nameTraditional,organism_wikidata,organism_name,organism_taxonomy_01domain,organism_taxonomy_02kingdom,organism_taxonomy_03phylum,organism_taxonomy_04class,organism_taxonomy_05order,organism_taxonomy_06family,organism_taxonomy_07tribe,organism_taxonomy_08genus,organism_taxonomy_09species,organism_taxonomy_10varietas\n";
const WITHANIA: &str = "Q1,Withania somnifera,Eukaryota,Archaeplastida,Streptophyta,Magnoliopsida,Solanales,Solanaceae,NA,Withania,Withania somnifera,NA\n";
const PANAX: &str = "Q2,Panax ginseng,Eukaryota,Archaeplastida,Streptophyta,Magnoliopsida,Apiales,Araliaceae,NA,Panax,Panax ginseng,NA\n";
const METADATA_HEADER: &str =
    "filename,sample_type,note,field_taxon_name_unified,ATTRIBUTE_col_genus,col_species\n";
const QUANT_HEADER: &str = "row ID,row identity,w.mzML Peak area,p.mzML Peak area\n";

/// Searches features 1 and 2 against a Withania and a Panax spectrum, reranked with the given tables.
fn taxonomic_search(
    directory: &std::path::Path,
    lotus: &str,
    metadata: &str,
    quant: &str,
) -> std::process::Output {
    fs::write(
        directory.join("query.mgf"),
        "BEGIN IONS\nFEATURE_ID=1\nPEPMASS=100\n10 100\n20 80\n30 50\nEND IONS\n\
         BEGIN IONS\nFEATURE_ID=2\nPEPMASS=100\n10 100\n20 80\n30 50\nEND IONS\n",
    )
    .unwrap();
    fs::write(
        directory.join("library.mgf"),
        "BEGIN IONS\nNAME=withania\nINCHIKEY=AAAAAAAAAAAAAA-111\nPEPMASS=100\n10 100\n21 80\n35 30\nEND IONS\n\
         BEGIN IONS\nNAME=panax\nINCHIKEY=BBBBBBBBBBBBBB-222\nPEPMASS=100\n10 100\n20 80\n30 50\nEND IONS\n",
    )
    .unwrap();
    fs::write(directory.join("lotus.csv"), lotus).unwrap();
    fs::write(directory.join("metadata.csv"), metadata).unwrap();
    fs::write(directory.join("quant.csv"), quant).unwrap();
    fs::write(
        directory.join("config.toml"),
        r#"[[jobs]]
query_mgf = "query.mgf"
library_mgf = "library.mgf"
output_json = "search.json"

[jobs.parse]
identifier = "FEATURE_ID"
library_identifier = "INCHIKEY"
min_peaks = 1

[jobs.search]
metric = "LinearCosine"
precursor_mz_tolerance = 0.1
fragment_mz_tolerance = 0.2
mz_power = 0.0
intensity_power = 1.0
top_n_peaks = 3
min_matched_peaks = 1
min_similarity_threshold = 0.0
top_n = 1

[jobs.taxonomy]
lotus_csv = "lotus.csv"
feature_quant_csv = "quant.csv"
sample_metadata_csv = "metadata.csv"
taxon_column = "field_taxon_name_unified"
"#,
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .current_dir(directory)
        .args(["search", "--config", "config.toml"])
        .output()
        .unwrap()
}

#[test]
fn search_cli_reads_escaped_quotation_marks_and_commas_in_a_lotus_name() {
    let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let directory = scratch.path();
    let lotus = format!(
        "{LOTUS_HEADER}AAAAAAAAAAAAAA-111,\"5,7-dihydroxy \"\"primed\"\" name\",{WITHANIA}BBBBBBBBBBBBBB-222,ginsenoside,{PANAX}"
    );
    let metadata = format!(
        "{METADATA_HEADER}w.mzML,sample,leaf,Withania somnifera,Withania,Withania somnifera\np.mzML,sample,root,Unlisted Panax,Panax,\n"
    );
    let quant = format!("{QUANT_HEADER}1,a,42,1\n2,b,0,50\n");
    let result = taxonomic_search(directory, &lotus, &metadata, &quant);
    assert!(result.status.success(), "{result:?}");
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(directory.join("search.json")).unwrap()).unwrap();
    let hits = parsed["result"]["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0]["library_index"], 0);
    assert_eq!(hits[0]["taxonomic_score"], 9.0);
    assert_eq!(hits[1]["library_index"], 1);
    assert_eq!(hits[1]["taxonomic_score"], 8.0);
}

#[test]
fn search_cli_rejects_taxonomy_tables_with_merged_or_truncated_rows() {
    let lotus = format!(
        "{LOTUS_HEADER}AAAAAAAAAAAAAA-111,withanolide,{WITHANIA}BBBBBBBBBBBBBB-222,ginsenoside,{PANAX}"
    );
    let metadata = format!(
        "{METADATA_HEADER}w.mzML,sample,leaf,Withania somnifera,Withania,Withania somnifera\np.mzML,sample,root,Unlisted Panax,Panax,\n"
    );
    let quant = format!("{QUANT_HEADER}1,a,42,1\n2,b,0,50\n");
    let lotus_quotes = format!(
        "{LOTUS_HEADER}AAAAAAAAAAAAAA-111,\"Unterminated name,{WITHANIA}BBBBBBBBBBBBBB-222,\"Second name,{PANAX}"
    );
    let lotus_truncated = format!(
        "{LOTUS_HEADER}AAAAAAAAAAAAAA-111,withanolide,{WITHANIA}BBBBBBBBBBBBBB-222,ginsenoside,Q2,Panax ginseng,Eukaryota\n"
    );
    let metadata_quotes = format!(
        "{METADATA_HEADER}w.mzML,sample,\"big leaf,Withania somnifera,Withania,Withania somnifera\np.mzML,sample,\"small root,Unlisted Panax,Panax,\n"
    );
    let quant_quotes = format!("{QUANT_HEADER}1,\"a,42,1\n2,\"b,0,50\n");
    for (lotus, metadata, quant, expected) in [
        (
            &lotus_quotes,
            &metadata,
            &quant,
            "LOTUS row at line 2 contains a line break",
        ),
        (
            &lotus_truncated,
            &metadata,
            &quant,
            "failed to parse LOTUS row",
        ),
        (
            &lotus,
            &metadata_quotes,
            &quant,
            "sample metadata row at line 2 contains a line break",
        ),
        (
            &lotus,
            &metadata,
            &quant_quotes,
            "feature quantification row at line 2 contains a line break",
        ),
    ] {
        let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let directory = scratch.path();
        let result = taxonomic_search(directory, lotus, metadata, quant);
        assert!(!result.status.success(), "{expected}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(expected),
            "{result:?}"
        );
        assert!(!directory.join("search.json").exists());
    }
}

const BUNDLE_LOTUS: &str = concat!(
    "structure_inchikey,structure_wikidata,organism_wikidata,organism_name,reference_wikidata,reference_doi,organism_taxonomy_01domain,organism_taxonomy_02kingdom,organism_taxonomy_03phylum,organism_taxonomy_04class,organism_taxonomy_05order,organism_taxonomy_06family,organism_taxonomy_07tribe,organism_taxonomy_08genus,organism_taxonomy_09species,organism_taxonomy_10varietas\n",
    "AAAAAAAAAAAAAA-UHFFFAOYSA-N,http://www.wikidata.org/entity/Q19,http://www.wikidata.org/entity/Q1,Withania somnifera,NA,NA,Eukaryota,Archaeplastida,Streptophyta,Magnoliopsida,Solanales,Solanaceae,NA,Withania,Withania somnifera,NA\n",
);
const BUNDLE_PROVENANCE: &str = r#"{"schema_version": 1, "batch_digest": "demo", "sources": [{"acquisition_id": "run-001", "filename": "w.mzML", "raw_path": "w.mzML", "sample_type": "sample"}, {"acquisition_id": "run-002", "filename": "blank.mzML", "raw_path": "blank.mzML", "sample_type": "blank"}]}"#;
const BUNDLE_METADATA: &str = "filename\tsample_type\tsource_taxon\nw.mzML\tsample\tWithania somnifera\nblank.mzML\tblank\tNA\n";
const MATRIX_HEADER: &str =
    "batch_feature_id\tmz\taligned_rt_seconds\tarea.run-001\tarea.run-002\n";

/// Writes the members of a Picoto batch bundle that carry sample occurrences.
fn write_picoto_bundle(directory: &std::path::Path, matrix: &str, provenance: &str) {
    let bundle = directory.join("bundle");
    fs::create_dir_all(&bundle).unwrap();
    fs::write(bundle.join("matrix.tsv"), matrix).unwrap();
    fs::write(bundle.join("provenance.json"), provenance).unwrap();
}

/// Searches feature BF1-demo-1 against one Withania spectrum, with sample sources from `bundle/`.
fn bundle_search(
    directory: &std::path::Path,
    metadata: &str,
    extra_taxonomy: &str,
) -> std::process::Output {
    fs::write(
        directory.join("query.mgf"),
        "BEGIN IONS\nFEATURE_ID=BF1-demo-1\nPEPMASS=100\n10 100\n20 80\n30 50\nEND IONS\n",
    )
    .unwrap();
    fs::write(
        directory.join("library.mgf"),
        "BEGIN IONS\nNAME=withania\nINCHIKEY=AAAAAAAAAAAAAA-UHFFFAOYSA-N\nPEPMASS=100\n10 100\n20 80\n30 50\nEND IONS\n",
    )
    .unwrap();
    fs::write(directory.join("lotus.csv"), BUNDLE_LOTUS).unwrap();
    fs::write(directory.join("metadata.tsv"), metadata).unwrap();
    fs::write(
        directory.join("search.toml"),
        format!(
            r#"[[jobs]]
query_mgf = "query.mgf"
library_mgf = "library.mgf"
output_json = "search.json"

[jobs.parse]
identifier = "FEATURE_ID"
library_identifier = "INCHIKEY"
min_peaks = 1

[jobs.search]
metric = "LinearCosine"
precursor_mz_tolerance = 0.1
fragment_mz_tolerance = 0.2
mz_power = 0.0
intensity_power = 1.0
top_n_peaks = 3
min_matched_peaks = 1
min_similarity_threshold = 0.0
top_n = 5

[jobs.taxonomy]
lotus_csv = "lotus.csv"
picoto_bundle = "bundle"
sample_metadata_csv = "metadata.tsv"
taxon_column = "source_taxon"
{extra_taxonomy}"#
        ),
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .current_dir(directory)
        .args(["search", "--config", "search.toml"])
        .output()
        .unwrap()
}

#[test]
fn search_cli_reads_sample_sources_from_a_picoto_bundle() {
    for (areas, taxonomic_score, shared_rank) in [
        ("42.0\t", 9.0, serde_json::json!("species")),
        ("\t42.0", 0.0, serde_json::Value::Null),
        ("0\t42.0", 0.0, serde_json::Value::Null),
    ] {
        let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let directory = scratch.path();
        write_picoto_bundle(
            directory,
            &format!("{MATRIX_HEADER}BF1-demo-1\t100.0\t60.0\t{areas}\n"),
            BUNDLE_PROVENANCE,
        );
        let result = bundle_search(directory, BUNDLE_METADATA, "");
        assert!(result.status.success(), "{result:?}");
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(directory.join("search.json")).unwrap())
                .unwrap();
        let hit = &parsed["result"]["hits"][0];
        assert_eq!(hit["taxonomic_score"], taxonomic_score, "{areas:?}");
        assert_eq!(hit["matched_shared_rank"], shared_rank, "{areas:?}");
        assert_eq!(
            parsed["picoto_bundle"],
            serde_json::json!({"path": "bundle", "batch_digest": "demo", "unresolved_taxa": []})
        );
    }
}

#[test]
fn search_cli_reports_sample_taxa_that_lotus_lacks_in_a_picoto_bundle() {
    let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let directory = scratch.path();
    write_picoto_bundle(
        directory,
        &format!(
            "{MATRIX_HEADER}BF1-demo-1\t100.0\t60.0\t42.0\t\nBF1-demo-2\t100.0\t60.0\t1.0\t3.0\nBF1-demo-3\t100.0\t60.0\t\t3.0\n"
        ),
        BUNDLE_PROVENANCE,
    );
    let result = bundle_search(
        directory,
        "filename\tsample_type\tsource_taxon\nw.mzML\tsample\tWithania somnifer\nblank.mzML\tblank\tPanax\n",
        "",
    );
    assert!(result.status.success(), "{result:?}");
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(directory.join("search.json")).unwrap()).unwrap();
    assert_eq!(parsed["result"]["hits"][0]["taxonomic_score"], 0.0);
    assert_eq!(
        parsed["picoto_bundle"]["unresolved_taxa"],
        serde_json::json!([{"taxon": "Withania somnifer", "features": 2}])
    );
    assert!(
        String::from_utf8_lossy(&result.stderr).contains(
            "sample taxon \"Withania somnifer\" is absent from LOTUS and sources 2 features"
        ),
        "{result:?}"
    );
}

#[test]
fn search_cli_rejects_inconsistent_picoto_bundles() {
    let row = "BF1-demo-1\t100.0\t60.0\t42.0\t\n";
    for (matrix, provenance, metadata, extra, expected) in [
        (
            format!("{MATRIX_HEADER}{row}{row}"),
            BUNDLE_PROVENANCE.to_string(),
            BUNDLE_METADATA,
            "",
            "matrix.tsv: duplicate batch_feature_id \"BF1-demo-1\"",
        ),
        (
            format!(
                "{}\tarea.run-003\n{}\t1.0\n",
                MATRIX_HEADER.trim_end_matches('\n'),
                row.trim_end_matches('\n')
            ),
            BUNDLE_PROVENANCE.to_string(),
            BUNDLE_METADATA,
            "",
            "matrix.tsv: column \"area.run-003\" names an acquisition absent from",
        ),
        (
            format!("{MATRIX_HEADER}BF1-demo-1\t100.0\t60.0\tabc\t\n"),
            BUNDLE_PROVENANCE.to_string(),
            BUNDLE_METADATA,
            "",
            "matrix.tsv: feature 'BF1-demo-1' has invalid intensity 'abc'",
        ),
        (
            format!("{MATRIX_HEADER}{row}"),
            BUNDLE_PROVENANCE.replace("blank.mzML", "other.mzML"),
            BUNDLE_METADATA,
            "",
            "provenance.json: filename \"other.mzML\" of acquisition \"run-002\" is absent from the sample metadata",
        ),
        (
            format!("{MATRIX_HEADER}{row}"),
            BUNDLE_PROVENANCE.replace(r#""batch_digest": "demo", "#, ""),
            BUNDLE_METADATA,
            "",
            "provenance.json: missing field `batch_digest`",
        ),
        (
            format!("{MATRIX_HEADER}{row}"),
            BUNDLE_PROVENANCE.to_string(),
            BUNDLE_METADATA,
            "feature_quant_csv = \"quant.csv\"\n",
            "sample_metadata_csv takes exactly one of feature_quant_csv and picoto_bundle",
        ),
    ] {
        let scratch = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let directory = scratch.path();
        write_picoto_bundle(directory, &matrix, &provenance);
        let result = bundle_search(directory, metadata, extra);
        assert!(!result.status.success(), "{expected}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(expected),
            "{expected}: {result:?}"
        );
        assert!(!directory.join("search.json").exists());
    }
}

#[test]
fn consensus_cli_merges_two_search_artifacts_into_one_annotation_per_query() {
    let dir = temp_dir("consensus");
    let left = dir.join("gnps.json");
    let right = dir.join("isdb.json");
    let config = dir.join("config.toml");
    let output_root = dir.join("out");
    let output_json = output_root.join("merged/consensus.json");
    let output_tsv = output_root.join("merged/consensus.tsv");
    write_search_artifact(
        &left,
        "gnps.mgf",
        vec![
            library_meta(0, "singleton", "BBBBBBBBBBBBBB-AAAA"),
            library_meta(1, "consensus_gnps", "AAAAAAAAAAAAAA-BBBB"),
        ],
        vec![
            SearchArtifactHit {
                query_index: 0,
                library_index: 0,
                rank: 1,
                rank_before_taxonomy: Some(2),
                spectral_score: 0.9,
                ms1_deviation_ppm: 1.0,
                taxonomic_score: 1.0,
                combined_score: 1.9,
                matches: 6,
                matched_organism_name: Some("Withania somnifera".to_string()),
                matched_organism_wikidata: Some("Q1".to_string()),
                matched_shared_rank: Some("species".to_string()),
                matched_short_inchikey: Some("BBBBBBBBBBBBBB".to_string()),
                matched_lotus_inchikey: None,
                matched_lotus_structure_wikidata: None,
                matched_lotus_reference_wikidata: None,
                matched_lotus_reference_doi: None,
            },
            SearchArtifactHit {
                query_index: 0,
                library_index: 1,
                rank: 3,
                rank_before_taxonomy: Some(4),
                spectral_score: 0.7,
                ms1_deviation_ppm: 2.0,
                taxonomic_score: 1.0,
                combined_score: 1.7,
                matches: 6,
                matched_organism_name: Some("Withania somnifera".to_string()),
                matched_organism_wikidata: Some("Q1".to_string()),
                matched_shared_rank: Some("species".to_string()),
                matched_short_inchikey: Some("AAAAAAAAAAAAAA".to_string()),
                matched_lotus_inchikey: None,
                matched_lotus_structure_wikidata: None,
                matched_lotus_reference_wikidata: None,
                matched_lotus_reference_doi: None,
            },
        ],
    );
    write_search_artifact(
        &right,
        "isdb.mgf",
        vec![
            library_meta(0, "other_singleton", "CCCCCCCCCCCCCC-DDDD"),
            library_meta(1, "consensus_isdb", "AAAAAAAAAAAAAA-CCCC"),
        ],
        vec![
            SearchArtifactHit {
                query_index: 0,
                library_index: 0,
                rank: 1,
                rank_before_taxonomy: Some(2),
                spectral_score: 0.85,
                ms1_deviation_ppm: 1.0,
                taxonomic_score: 1.0,
                combined_score: 1.85,
                matches: 6,
                matched_organism_name: Some("Withania somnifera".to_string()),
                matched_organism_wikidata: Some("Q1".to_string()),
                matched_shared_rank: Some("species".to_string()),
                matched_short_inchikey: Some("CCCCCCCCCCCCCC".to_string()),
                matched_lotus_inchikey: None,
                matched_lotus_structure_wikidata: None,
                matched_lotus_reference_wikidata: None,
                matched_lotus_reference_doi: None,
            },
            SearchArtifactHit {
                query_index: 0,
                library_index: 1,
                rank: 2,
                rank_before_taxonomy: Some(3),
                spectral_score: 0.75,
                ms1_deviation_ppm: 2.0,
                taxonomic_score: 1.0,
                combined_score: 1.75,
                matches: 6,
                matched_organism_name: Some("Withania somnifera".to_string()),
                matched_organism_wikidata: Some("Q1".to_string()),
                matched_shared_rank: Some("species".to_string()),
                matched_short_inchikey: Some("AAAAAAAAAAAAAA".to_string()),
                matched_lotus_inchikey: None,
                matched_lotus_structure_wikidata: None,
                matched_lotus_reference_wikidata: None,
                matched_lotus_reference_doi: None,
            },
        ],
    );
    write_file(
        &config,
        &format!(
            r#"
output_dir = "{}"

[[jobs]]
name = "merged"
left_search_json = "{}"
right_search_json = "{}"
left_name = "gnps"
right_name = "isdb"
"#,
            output_root.display(),
            left.display(),
            right.display(),
        ),
    );

    let output = Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .arg("consensus")
        .arg("--config")
        .arg(&config)
        .output()
        .expect("run consensus cli");
    assert!(output.status.success(), "{output:?}");

    let json = fs::read_to_string(output_json).expect("json output");
    let parsed: ConsensusArtifact = serde_json::from_str(&json).expect("valid consensus json");
    let annotation = parsed.result.queries[0]
        .annotation
        .as_ref()
        .expect("annotation");
    assert_eq!(annotation.consensus_key.as_deref(), Some("AAAAAAAAAAAAAA"));
    assert_eq!(annotation.support_count, 2);
    assert_eq!(annotation.best_rank_by_input["gnps"], 3);
    assert_eq!(annotation.best_rank_by_input["isdb"], 2);

    let tsv = fs::read_to_string(output_tsv).expect("tsv output");
    let header = tsv.lines().next().expect("tsv header");
    assert!(header.contains("best_rank_gnps"));
    assert!(header.contains("best_rank_isdb"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn network_cli_writes_network_json_and_csvs() {
    let dir = temp_dir("network");
    let input = dir.join("query.mgf");
    let config = dir.join("config.toml");
    let output_root = dir.join("out");
    let output_json = output_root.join("network/network.json");
    let output_csv_dir = output_root.join("network/csv");
    write_file(
        &input,
        concat!(
            "BEGIN IONS\nNAME=a\nFEATURE_ID=1\nPEPMASS=100.0\n10 100\n20 80\n30 50\nEND IONS\n",
            "BEGIN IONS\nNAME=b\nFEATURE_ID=2\nPEPMASS=100.1\n10 100\n20 80\n30 50\nEND IONS\n"
        ),
    );
    write_file(
        &config,
        &format!(
            r#"
output_dir = "{}"

[[jobs]]
name = "network"
input_mgf = "{}"

[jobs.parse]
min_peaks = 2
max_peaks = 1000

[jobs.build.compute]
metric = "LinearCosine"
fragment_mz_tolerance = 0.2
mz_power = 0.0
intensity_power = 1.0
top_n_peaks = 2

[jobs.build]
threshold = 0.0
min_matched_peaks = 2
top_k = 5
"#,
            output_root.display(),
            input.display(),
        ),
    );

    let output = Command::new(env!("CARGO_BIN_EXE_spectral-matcher"))
        .arg("network")
        .arg("--config")
        .arg(&config)
        .output()
        .expect("run network cli");
    assert!(output.status.success(), "{output:?}");
    assert!(output_json.exists());
    assert!(output_csv_dir.join("nodes.csv").exists());
    assert!(output_csv_dir.join("edges.csv").exists());
    let nodes_csv = fs::read_to_string(output_csv_dir.join("nodes.csv")).expect("nodes csv");
    let edges_csv = fs::read_to_string(output_csv_dir.join("edges.csv")).expect("edges csv");
    assert!(nodes_csv.starts_with("node_id,precursor_mz,num_peaks,component_id,degree\n"));
    assert!(nodes_csv.contains("1,100.000000,3,0,1\n"));
    assert!(nodes_csv.contains("2,100.100000,3,0,1\n"));
    assert!(edges_csv.contains("1,2,"));
    let _ = fs::remove_dir_all(dir);
}
