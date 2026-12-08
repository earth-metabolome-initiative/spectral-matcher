//! Offline import of the SIRIUS 6 all-structures summary.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Batch {
    output_dir: Option<PathBuf>,
    jobs: Vec<Job>,
}

#[derive(Deserialize)]
struct Job {
    name: Option<String>,
    submitted_features_tsv: PathBuf,
    structures_tsv: PathBuf,
    output_json: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Artifact {
    pub(super) features: BTreeMap<String, Vec<Candidate>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Candidate {
    #[serde(rename = "structurePerIdRank")]
    pub(super) rank: u64,
    #[serde(rename = "CSI:FingerIDScore")]
    pub(super) score: String,
    #[serde(rename = "InChIkey2D")]
    pub(super) connectivity: String,
    #[serde(rename = "formulaId")]
    formula_id: String,
}

pub(super) fn open_table(path: &Path) -> csv::Result<csv::Reader<std::fs::File>> {
    csv::ReaderBuilder::new().delimiter(b'\t').from_path(path)
}

fn submissions(path: &Path) -> Result<Artifact> {
    let mut table = open_table(path)?;
    ensure!(
        table.headers()?.iter().eq(["mappingFeatureId"]),
        "expected a single mappingFeatureId column"
    );
    let mut features = BTreeMap::new();
    let mut record = csv::StringRecord::new();
    let mut row = 1;
    while table.read_record(&mut record)? {
        row += 1;
        let identifier = &record[0];
        ensure!(
            !identifier.contains(['\n', '\r']),
            "row {row}: mappingFeatureId contains a line break, which an unescaped quotation mark causes"
        );
        ensure!(
            !identifier.trim().is_empty(),
            "row {row}: blank mappingFeatureId"
        );
        ensure!(
            features.insert(identifier.to_owned(), Vec::new()).is_none(),
            "row {row}: duplicate submitted mappingFeatureId {identifier:?}"
        );
    }
    Ok(Artifact { features })
}

/// Opens a SIRIUS summary, whose writer never escapes a quotation mark inside a value.
fn open_summary(path: &Path) -> csv::Result<csv::Reader<std::fs::File>> {
    csv::ReaderBuilder::new()
        .delimiter(b'\t')
        .quoting(false)
        .from_path(path)
}

/// Strips the pair of quotation marks that SIRIUS `--quote-strings` wraps around a text value.
fn unwrapped(field: &str) -> Option<&str> {
    field.strip_prefix('"')?.strip_suffix('"')
}

/// Returns a text value as SIRIUS held it. A null stays bare in a quoted summary.
fn text(field: &str, quoted: bool) -> &str {
    if quoted {
        unwrapped(field).unwrap_or(field)
    } else {
        field
    }
}

fn column(headers: &csv::StringRecord, name: &str, quoted: bool) -> Result<usize> {
    let mut indices = headers
        .iter()
        .enumerate()
        .filter(|(_, header)| text(header, quoted) == name);
    let (index, _) = indices
        .next()
        .with_context(|| format!("missing {name} column"))?;
    ensure!(indices.next().is_none(), "duplicate {name} column");
    Ok(index)
}

fn import_rows(path: &Path, artifact: &mut Artifact) -> Result<()> {
    let mut table = open_summary(path)?;
    let headers = table.headers()?;
    let quoted = headers.iter().all(|header| unwrapped(header).is_some());
    let feature = column(headers, "mappingFeatureId", quoted)?;
    let rank = column(headers, "structurePerIdRank", quoted)?;
    let score = column(headers, "CSI:FingerIDScore", quoted)?;
    let connectivity = column(headers, "InChIkey2D", quoted)?;
    let formula = column(headers, "formulaId", quoted)?;
    let mut record = csv::StringRecord::new();
    let mut row = 1;
    while table.read_record(&mut record)? {
        row += 1;
        let identifier = text(&record[feature], quoted);
        ensure!(
            !identifier.trim().is_empty(),
            "row {row}: blank mappingFeatureId"
        );
        let candidates = artifact
            .features
            .get_mut(identifier)
            .with_context(|| format!("row {row}: unsubmitted mappingFeatureId {identifier:?}"))?;
        let source_rank = record[rank]
            .parse()
            .with_context(|| format!("row {row}: invalid structurePerIdRank"))?;
        ensure!(
            source_rank > 0,
            "row {row}: structurePerIdRank must be positive"
        );
        ensure!(
            record[score].parse::<f64>().is_ok_and(f64::is_finite),
            "row {row}: invalid CSI:FingerIDScore"
        );
        let structure = text(&record[connectivity], quoted);
        ensure!(!structure.trim().is_empty(), "row {row}: blank InChIkey2D");
        let formula_id = text(&record[formula], quoted);
        ensure!(!formula_id.trim().is_empty(), "row {row}: blank formulaId");
        candidates.push(Candidate {
            rank: source_rank,
            score: record[score].to_owned(),
            connectivity: structure.to_owned(),
            formula_id: formula_id.to_owned(),
        });
    }
    Ok(())
}

pub(super) fn run(path: &Path) -> Result<()> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let batch: Batch =
        toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    ensure!(
        !batch.jobs.is_empty(),
        "config must contain at least one [[jobs]] entry"
    );
    for job in batch.jobs {
        let output = match job.output_json {
            Some(path) => path,
            None => {
                let root = batch
                    .output_dir
                    .as_deref()
                    .context("set output_dir or output_json")?;
                let name = super::output_job_name("import-sirius", job.name.as_deref())
                    .map_err(anyhow::Error::msg)?;
                root.join(name).join("candidates.json")
            }
        };
        let mut artifact = submissions(&job.submitted_features_tsv)
            .with_context(|| format!("reading {}", job.submitted_features_tsv.display()))?;
        import_rows(&job.structures_tsv, &mut artifact)
            .with_context(|| format!("reading {}", job.structures_tsv.display()))?;
        let json = serde_json::to_string_pretty(&artifact)?;
        spectral_matcher::save_json_to_path(&output, &json).map_err(anyhow::Error::msg)?;
    }
    Ok(())
}
