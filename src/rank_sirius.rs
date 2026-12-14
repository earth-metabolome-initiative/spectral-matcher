//! Offline LOTUS ordering of imported SIRIUS structure candidates.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use spectral_matcher::feature_taxonomy::{
    DEFAULT_TAXON_COLUMN, FeatureTaxonomyIndex, load_feature_taxonomy,
};
use spectral_matcher::taxonomy::{
    LotusMetadataIndex, TaxonomicMatch, TaxonomicRank, TaxonomyLineage, load_lotus_path,
    short_inchikey,
};
use spectral_matcher::{FeatureTaxonomySources, PicotoBundleRecord};

use super::sirius::{Artifact, Candidate, open_table};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    candidates_json: PathBuf,
    lotus_csv: PathBuf,
    source_taxa_tsv: Option<PathBuf>,
    picoto_bundle: Option<PathBuf>,
    sample_metadata_csv: Option<PathBuf>,
    taxon_column: Option<String>,
    output_json: PathBuf,
}

#[derive(Serialize)]
struct Ranked<'a> {
    features: &'a BTreeMap<String, Vec<Candidate>>,
    lotus_order: BTreeMap<&'a str, Vec<Entry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    picoto_bundle: Option<&'a PicotoBundleRecord>,
}

/// Source lineages of each feature, from a feature-to-taxon table or from sample occurrences.
enum Sources<'a> {
    Table(HashMap<&'a str, TaxonomyLineage>),
    Samples(FeatureTaxonomyIndex),
}

/// One candidate at its position in the LOTUS order of a feature.
#[derive(Serialize)]
struct Entry {
    /// Zero-based index into the feature's native candidate array.
    row: usize,
    #[serde(rename = "structurePerIdRank")]
    rank: u64,
    rank_term: f64,
    taxonomic_bonus: u8,
    combined_score: f64,
    #[serde(flatten)]
    occurrence: Occurrence,
}

/// Selected LOTUS occurrence, named as in the search artifact.
#[derive(Serialize, Default)]
struct Occurrence {
    matched_shared_rank: Option<&'static str>,
    matched_organism_name: Option<String>,
    matched_organism_wikidata: Option<String>,
    matched_lotus_inchikey: Option<String>,
    matched_lotus_structure_wikidata: Option<String>,
    matched_lotus_reference_wikidata: Option<String>,
    matched_lotus_reference_doi: Option<String>,
}

impl From<TaxonomicMatch> for Occurrence {
    fn from(matched: TaxonomicMatch) -> Self {
        Self {
            matched_shared_rank: matched.shared_rank.map(TaxonomicRank::label),
            matched_organism_name: matched.matched_organism_name,
            matched_organism_wikidata: matched.matched_organism_wikidata,
            matched_lotus_inchikey: matched.matched_lotus_inchikey,
            matched_lotus_structure_wikidata: matched.matched_lotus_structure_wikidata,
            matched_lotus_reference_wikidata: matched.matched_lotus_reference_wikidata,
            matched_lotus_reference_doi: matched.matched_lotus_reference_doi,
        }
    }
}

/// Sign, significant digits and power of ten of a finite decimal, equal exactly when the values are.
#[derive(PartialEq, Eq, Hash)]
struct Decimal {
    negative: bool,
    digits: String,
    exponent: i64,
}

/// Reads a finite decimal literal such as `-80`, `-8e1` or `0.50` without rounding it.
fn decimal(text: &str) -> Option<Decimal> {
    if !text.parse::<f64>().is_ok_and(f64::is_finite) {
        return None;
    }
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(unsigned) => (true, unsigned),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i64>().ok()?),
        None => (unsigned, 0),
    };
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut digits = [integer, fraction].concat();
    let significant = digits.trim_end_matches('0').len();
    let trailing_zeros = digits.len() - significant;
    digits.truncate(significant);
    let leading_zeros = digits.len() - digits.trim_start_matches('0').len();
    digits.drain(..leading_zeros);
    if digits.is_empty() {
        return Some(Decimal {
            negative: false,
            digits,
            exponent: 0,
        });
    }
    let exponent = exponent
        .checked_sub(i64::try_from(fraction.len()).ok()?)?
        .checked_add(i64::try_from(trailing_zeros).ok()?)?;
    Some(Decimal {
        negative,
        digits,
        exponent,
    })
}

/// Reads the feature-to-source-taxon table and resolves each taxon through LOTUS.
fn source_lineages<'a>(
    path: &Path,
    features: &'a BTreeMap<String, Vec<Candidate>>,
    lotus: &LotusMetadataIndex,
) -> Result<HashMap<&'a str, TaxonomyLineage>> {
    let mut table = open_table(path)?;
    ensure!(
        table
            .headers()?
            .iter()
            .eq(["mappingFeatureId", "source_taxon"]),
        "expected mappingFeatureId and source_taxon columns"
    );
    let mut sources = HashMap::new();
    let mut record = csv::StringRecord::new();
    let mut row = 1;
    while table.read_record(&mut record)? {
        row += 1;
        ensure!(
            !record.as_slice().contains(['\n', '\r']),
            "row {row}: a value contains a line break, which an unescaped quotation mark causes"
        );
        let identifier = &record[0];
        let taxon = &record[1];
        let (feature, _) = features
            .get_key_value(identifier)
            .with_context(|| format!("row {row}: unknown mappingFeatureId {identifier:?}"))?;
        ensure!(
            !sources.contains_key(feature.as_str()),
            "row {row}: duplicate mappingFeatureId {identifier:?}"
        );
        ensure!(!taxon.trim().is_empty(), "row {row}: blank source_taxon");
        let resolved = lotus
            .resolve_query_lineage(taxon)
            .with_context(|| format!("row {row}: source_taxon {taxon:?} not found in LOTUS"))?;
        sources.insert(feature.as_str(), resolved.lineage);
    }
    Ok(sources)
}

struct Placed {
    row: usize,
    score_group: usize,
    matched: Option<TaxonomicMatch>,
}

impl Placed {
    fn bonus(&self) -> u8 {
        self.matched.as_ref().map_or(0, |matched| matched.score)
    }
}

/// Orders one feature's candidates by LOTUS bonus, then score group, then native order.
fn lotus_order<'s>(
    candidates: &[Candidate],
    sources: impl Iterator<Item = &'s TaxonomyLineage> + Clone,
    lotus: &LotusMetadataIndex,
) -> Result<Vec<Entry>> {
    let mut native: Vec<usize> = (0..candidates.len()).collect();
    native.sort_by_key(|&row| candidates[row].rank);

    let mut placed = Vec::with_capacity(native.len());
    let mut finished_groups = HashSet::new();
    let mut open_group: Option<Decimal> = None;
    let mut groups = 0_usize;
    let mut previous_score = None;
    for row in native {
        let candidate = &candidates[row];
        let score = candidate.score.as_str();
        if previous_score != Some(score) {
            let value =
                decimal(score).with_context(|| format!("invalid CSI:FingerIDScore {score:?}"))?;
            if open_group.as_ref() != Some(&value) {
                ensure!(
                    !finished_groups.contains(&value),
                    "CSI:FingerIDScore {score:?} at structurePerIdRank {} repeats an earlier score group",
                    candidate.rank
                );
                if let Some(finished) = open_group.replace(value) {
                    finished_groups.insert(finished);
                }
                groups += 1;
            }
            previous_score = Some(score);
        }
        let matched = short_inchikey(&candidate.connectivity)
            .and_then(|short| lotus.match_sources(&short, sources.clone()));
        placed.push(Placed {
            row,
            score_group: groups - 1,
            matched,
        });
    }
    // The sort is stable, so ties keep native order.
    placed.sort_by_key(|placed| (Reverse(placed.bonus()), placed.score_group));

    Ok(placed
        .into_iter()
        .map(|placed| {
            let bonus = placed.bonus();
            let rank_term = (groups - 1 - placed.score_group) as f64 / groups as f64;
            Entry {
                row: placed.row,
                rank: candidates[placed.row].rank,
                rank_term,
                taxonomic_bonus: bonus,
                combined_score: rank_term + f64::from(bonus),
                occurrence: placed.matched.map_or_default(Occurrence::from),
            }
        })
        .collect())
}

fn write(path: &Path, ranked: &Ranked) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut output = std::io::BufWriter::new(std::fs::File::create(path)?);
    serde_json::to_writer_pretty(&mut output, ranked)?;
    output.flush()?;
    Ok(())
}

pub(super) fn run(path: &Path) -> Result<()> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let job: Job = toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    let artifact: Artifact = {
        let bytes = std::fs::read(&job.candidates_json)
            .with_context(|| format!("reading {}", job.candidates_json.display()))?;
        serde_json::from_slice(&bytes)
            .with_context(|| format!("parsing {}", job.candidates_json.display()))?
    };
    let lotus = load_lotus_path(&job.lotus_csv).map_err(anyhow::Error::msg)?;
    let sources = match (
        job.source_taxa_tsv,
        job.picoto_bundle,
        job.sample_metadata_csv,
        job.taxon_column,
    ) {
        (Some(table), None, None, None) => Sources::Table(
            source_lineages(&table, &artifact.features, &lotus)
                .with_context(|| format!("reading {}", table.display()))?,
        ),
        (None, Some(bundle), Some(metadata), taxon_column) => {
            let index = load_feature_taxonomy(
                &FeatureTaxonomySources {
                    quant_csv_text: None,
                    quant_csv_path: None,
                    picoto_bundle_path: Some(bundle.display().to_string()),
                    metadata_csv_text: None,
                    metadata_csv_path: Some(metadata.display().to_string()),
                    taxon_column: taxon_column.unwrap_or_else(|| DEFAULT_TAXON_COLUMN.to_owned()),
                },
                &lotus,
            )
            .map_err(anyhow::Error::msg)?;
            if let Some(bundle) = index.bundle() {
                super::report_unresolved_taxa("rank-sirius", bundle);
            }
            Sources::Samples(index)
        }
        _ => bail!(
            "give either source_taxa_tsv, or picoto_bundle with sample_metadata_csv and an optional taxon_column"
        ),
    };
    let lotus_order = artifact
        .features
        .iter()
        .map(|(feature, candidates)| {
            let order = match &sources {
                Sources::Table(table) => {
                    lotus_order(candidates, table.get(feature.as_str()).into_iter(), &lotus)
                }
                Sources::Samples(index) => lotus_order(candidates, index.sources(feature), &lotus),
            }
            .with_context(|| format!("feature {feature:?}"))?;
            Ok((feature.as_str(), order))
        })
        .collect::<Result<_>>()?;
    let ranked = Ranked {
        features: &artifact.features,
        lotus_order,
        picoto_bundle: match &sources {
            Sources::Table(_) => None,
            Sources::Samples(index) => index.bundle(),
        },
    };
    write(&job.output_json, &ranked)
        .with_context(|| format!("writing {}", job.output_json.display()))
}

#[cfg(test)]
mod tests {
    use super::decimal;

    #[test]
    fn decimal_compares_values_exactly_across_spellings() {
        for (left, right) in [
            ("-80", "-8e1"),
            ("0.50", "5E-1"),
            ("+12.0", "0012"),
            ("1200", "1.2e3"),
            ("-0", "0.0e7"),
        ] {
            assert!(decimal(left).is_some(), "{left}");
            assert!(decimal(left) == decimal(right), "{left} {right}");
        }
        for (left, right) in [
            ("-80", "80"),
            ("12", "1.2"),
            ("1e2", "1e3"),
            ("0.1", "0.10000000000000001"),
        ] {
            assert!(decimal(left).is_some() && decimal(right).is_some());
            assert!(decimal(left) != decimal(right), "{left} {right}");
        }
        for invalid in ["", "abc", "1e", "inf", "NaN", "1e400"] {
            assert!(decimal(invalid).is_none(), "{invalid}");
        }
    }
}
