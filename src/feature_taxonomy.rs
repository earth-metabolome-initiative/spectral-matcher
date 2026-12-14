//! Joins positive feature intensities from an MZmine quantification table or a Picoto batch bundle to biological sample lineages.

use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde::Deserialize;

use crate::api::{FeatureTaxonomySources, PicotoBundleRecord, UnresolvedTaxon};
use crate::taxonomy::{LotusMetadataIndex, TaxonomyLineage, merged_rows_error};

pub const DEFAULT_TAXON_COLUMN: &str = "field_taxon_name_unified";

/// Biological sample lineages of each feature, keyed by feature identifier.
#[derive(Debug)]
pub struct FeatureTaxonomyIndex {
    samples: Vec<TaxonomyLineage>,
    features: HashMap<String, Vec<usize>>,
    bundle: Option<PicotoBundleRecord>,
}

impl FeatureTaxonomyIndex {
    /// Lineages of the biological samples in which the feature occurs, none for an unknown feature.
    pub fn sources(&self, feature: &str) -> impl Iterator<Item = &TaxonomyLineage> + Clone {
        self.features
            .get(feature)
            .into_iter()
            .flatten()
            .map(|&sample| &self.samples[sample])
    }

    /// Picoto bundle the occurrences were read from.
    #[must_use]
    pub fn bundle(&self) -> Option<&PicotoBundleRecord> {
        self.bundle.as_ref()
    }

    pub(crate) fn into_bundle(self) -> Option<PicotoBundleRecord> {
        self.bundle
    }
}

/// What the features occurring in a file draw from its metadata row.
#[derive(Clone, Copy)]
enum FileSource {
    /// Index into the sample lineages.
    Lineage(usize),
    /// Index into the sample taxa that LOTUS lacks.
    Unresolved(usize),
    /// A QC or blank row, or a row without a taxon.
    Nothing,
}

impl FileSource {
    /// Precedence among rows naming the same file, so that a biological sample row wins.
    fn precedence(self) -> u8 {
        match self {
            Self::Lineage(_) => 2,
            Self::Unresolved(_) => 1,
            Self::Nothing => 0,
        }
    }
}

struct SampleMetadata {
    lineages: Vec<TaxonomyLineage>,
    unresolved: Vec<String>,
    files: HashMap<String, FileSource>,
}

#[derive(Deserialize)]
struct Provenance {
    batch_digest: String,
    sources: Vec<Acquisition>,
}

#[derive(Deserialize)]
struct Acquisition {
    acquisition_id: String,
    filename: String,
}

fn input_bytes<'a>(
    text: Option<&'a str>,
    path: Option<&str>,
    name: &str,
) -> Result<Cow<'a, [u8]>, String> {
    if let Some(text) = text {
        return Ok(Cow::Borrowed(text.as_bytes()));
    }
    if let Some(path) = path {
        #[cfg(not(target_arch = "wasm32"))]
        {
            return std::fs::read(path)
                .map(Cow::Owned)
                .map_err(|err| format!("cannot read {name} {path}: {err}"));
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = path;
            return Err(format!("{name} path loading is unavailable on wasm"));
        }
    }
    Err(format!("missing {name} CSV text or path"))
}

fn required_column(headers: &csv::StringRecord, name: &str) -> Result<usize, String> {
    headers
        .iter()
        .position(|header| header == name)
        .ok_or_else(|| format!("missing required CSV column '{name}'"))
}

/// Lineage of a metadata row, the taxon name when LOTUS lacks it, or nothing when the row names no taxon.
fn metadata_taxon<'row>(
    row: &'row csv::StringRecord,
    rank_columns: &[Option<usize>; 10],
    taxon_column: usize,
    lotus: &LotusMetadataIndex,
) -> Option<Result<TaxonomyLineage, &'row str>> {
    let values = rank_columns.map(|column| {
        column
            .and_then(|index| row.get(index))
            .map(str::trim)
            .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case("NA"))
            .map(str::to_owned)
    });
    if values.iter().any(Option::is_some) {
        return Some(Ok(TaxonomyLineage::from_rank_values(values)));
    }
    let name = row
        .get(taxon_column)
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case("NA"))?;
    Some(
        lotus
            .resolve_query_lineage(name)
            .map(|query| query.lineage)
            .ok_or(name),
    )
}

/// Reads the sample metadata table, tab separated when its header line holds a tab and comma separated otherwise.
fn read_metadata(
    sources: &FeatureTaxonomySources,
    lotus: &LotusMetadataIndex,
) -> Result<SampleMetadata, String> {
    let bytes = input_bytes(
        sources.metadata_csv_text.as_deref(),
        sources.metadata_csv_path.as_deref(),
        "sample metadata",
    )?;
    let header = bytes
        .split(|&byte| byte == b'\n')
        .next()
        .unwrap_or_default();
    let delimiter = if header.contains(&b'\t') { b'\t' } else { b',' };
    let mut metadata = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .from_reader(bytes.as_ref());
    let headers = metadata
        .headers()
        .map_err(|err| format!("sample metadata headers: {err}"))?;
    let filename_column = required_column(headers, "filename")?;
    let taxon_column = required_column(headers, &sources.taxon_column)?;
    let sample_type_column = headers.iter().position(|header| header == "sample_type");
    let rank_names = [
        "col_domain",
        "col_kingdom",
        "col_phylum",
        "col_class",
        "col_order",
        "ATTRIBUTE_col_family",
        "col_tribe",
        "ATTRIBUTE_col_genus",
        "col_species",
        "col_varietas",
    ];
    let rank_columns = rank_names.map(|name| headers.iter().position(|header| header == name));
    let mut lineages = Vec::new();
    let mut unresolved = Vec::new();
    let mut unresolved_by_name = HashMap::new();
    let mut files = HashMap::new();
    for row in metadata.records() {
        let row = row.map_err(|err| format!("sample metadata row: {err}"))?;
        if let Some(error) = merged_rows_error(&row, "sample metadata") {
            return Err(error);
        }
        let filename = row.get(filename_column).unwrap_or("").trim();
        if filename.is_empty() {
            continue;
        }
        let biological = sample_type_column.is_none_or(|column| {
            row.get(column)
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("sample")
        });
        let source = if biological {
            match metadata_taxon(&row, &rank_columns, taxon_column, lotus) {
                Some(Ok(lineage)) => {
                    lineages.push(lineage);
                    FileSource::Lineage(lineages.len() - 1)
                }
                Some(Err(name)) => FileSource::Unresolved(
                    *unresolved_by_name
                        .entry(name.to_owned())
                        .or_insert_with(|| {
                            unresolved.push(name.to_owned());
                            unresolved.len() - 1
                        }),
                ),
                None => FileSource::Nothing,
            }
        } else {
            FileSource::Nothing
        };
        match files.entry(filename.to_owned()) {
            Entry::Vacant(entry) => {
                entry.insert(source);
            }
            Entry::Occupied(mut entry) => {
                if let (FileSource::Lineage(_), FileSource::Lineage(_)) = (*entry.get(), source) {
                    return Err(format!("duplicate sample metadata filename '{filename}'"));
                }
                if source.precedence() > entry.get().precedence() {
                    entry.insert(source);
                }
            }
        }
    }
    Ok(SampleMetadata {
        lineages,
        unresolved,
        files,
    })
}

/// Indices paired with the columns whose cell records the feature with a finite intensity above zero.
fn occurrences(
    row: &csv::StringRecord,
    columns: &[(usize, usize)],
    feature: &str,
) -> Result<Vec<usize>, String> {
    let mut found = Vec::new();
    for &(column, index) in columns {
        let value = row.get(column).unwrap_or("").trim();
        if value.is_empty() {
            continue;
        }
        let intensity: f64 = value
            .parse()
            .map_err(|err| format!("feature '{feature}' has invalid intensity '{value}': {err}"))?;
        if intensity.is_finite() && intensity > 0.0 {
            found.push(index);
        }
    }
    Ok(found)
}

fn read_mzmine(
    sources: &FeatureTaxonomySources,
    metadata: &SampleMetadata,
) -> Result<HashMap<String, Vec<usize>>, String> {
    let quant_bytes = input_bytes(
        sources.quant_csv_text.as_deref(),
        sources.quant_csv_path.as_deref(),
        "feature quantification",
    )?;
    let mut quant = csv::Reader::from_reader(quant_bytes.as_ref());
    let headers = quant
        .headers()
        .map_err(|err| format!("feature quantification headers: {err}"))?;
    let feature_column = required_column(headers, "row ID")?;
    let sample_columns: Vec<_> = headers
        .iter()
        .enumerate()
        .filter_map(|(column, header)| {
            match metadata.files.get(header.strip_suffix(" Peak area")?) {
                Some(&FileSource::Lineage(sample)) => Some((column, sample)),
                _ => None,
            }
        })
        .collect();
    if sample_columns.is_empty() {
        return Err(
            "no feature quantification sample columns match biological metadata filenames"
                .to_string(),
        );
    }
    let mut features = HashMap::new();
    for row in quant.records() {
        let row = row.map_err(|err| format!("feature quantification row: {err}"))?;
        if let Some(error) = merged_rows_error(&row, "feature quantification") {
            return Err(error);
        }
        let id = row.get(feature_column).unwrap_or("").trim();
        if id.is_empty() {
            return Err("feature quantification row has an empty row ID".to_string());
        }
        let contributors = occurrences(&row, &sample_columns, id)?;
        if features.insert(id.to_string(), contributors).is_some() {
            return Err(format!("duplicate feature quantification row ID '{id}'"));
        }
    }
    Ok(features)
}

/// Reads the occurrences in `matrix.tsv` and the acquisition filenames in `provenance.json` of a Picoto batch bundle.
fn read_bundle(
    directory: &str,
    metadata: &SampleMetadata,
) -> Result<(HashMap<String, Vec<usize>>, PicotoBundleRecord), String> {
    let provenance_path = Path::new(directory)
        .join("provenance.json")
        .display()
        .to_string();
    let bytes = input_bytes(None, Some(&provenance_path), "Picoto bundle provenance")?;
    let provenance: Provenance =
        serde_json::from_slice(&bytes).map_err(|err| format!("{provenance_path}: {err}"))?;
    let mut acquisitions = HashMap::with_capacity(provenance.sources.len());
    for acquisition in &provenance.sources {
        let source = metadata.files.get(&acquisition.filename).ok_or_else(|| {
            format!(
                "{provenance_path}: filename {:?} of acquisition {:?} is absent from the sample metadata",
                acquisition.filename, acquisition.acquisition_id
            )
        })?;
        acquisitions.insert(acquisition.acquisition_id.as_str(), *source);
    }

    let matrix_path = Path::new(directory)
        .join("matrix.tsv")
        .display()
        .to_string();
    let bytes = input_bytes(None, Some(&matrix_path), "Picoto bundle matrix")?;
    let mut matrix = csv::ReaderBuilder::new()
        .delimiter(b'\t')
        .from_reader(bytes.as_ref());
    let headers = matrix
        .headers()
        .map_err(|err| format!("{matrix_path} headers: {err}"))?;
    let feature_column = required_column(headers, "batch_feature_id")
        .map_err(|err| format!("{matrix_path}: {err}"))?;
    let mut sample_columns = Vec::new();
    let mut unresolved_columns = Vec::new();
    for (column, header) in headers.iter().enumerate() {
        let Some(acquisition) = header.strip_prefix("area.") else {
            continue;
        };
        match acquisitions.get(acquisition) {
            None => {
                return Err(format!(
                    "{matrix_path}: column {header:?} names an acquisition absent from {provenance_path}"
                ));
            }
            Some(&FileSource::Lineage(sample)) => sample_columns.push((column, sample)),
            Some(&FileSource::Unresolved(taxon)) => unresolved_columns.push((column, taxon)),
            Some(FileSource::Nothing) => {}
        }
    }
    let mut unresolved_features = vec![0_usize; metadata.unresolved.len()];
    let mut features = HashMap::new();
    for row in matrix.records() {
        let row = row.map_err(|err| format!("{matrix_path} row: {err}"))?;
        if let Some(error) = merged_rows_error(&row, &matrix_path) {
            return Err(error);
        }
        let id = row.get(feature_column).unwrap_or("").trim();
        if id.is_empty() {
            return Err(format!(
                "{matrix_path}: a row has an empty batch_feature_id"
            ));
        }
        let contributors = occurrences(&row, &sample_columns, id)
            .map_err(|err| format!("{matrix_path}: {err}"))?;
        let mut unresolved = occurrences(&row, &unresolved_columns, id)
            .map_err(|err| format!("{matrix_path}: {err}"))?;
        unresolved.sort_unstable();
        unresolved.dedup();
        for taxon in unresolved {
            unresolved_features[taxon] += 1;
        }
        if features.insert(id.to_owned(), contributors).is_some() {
            return Err(format!("{matrix_path}: duplicate batch_feature_id {id:?}"));
        }
    }
    let record = PicotoBundleRecord {
        path: directory.to_owned(),
        batch_digest: provenance.batch_digest,
        unresolved_taxa: unresolved_columns
            .iter()
            .map(|&(_, taxon)| {
                (
                    metadata.unresolved[taxon].as_str(),
                    unresolved_features[taxon],
                )
            })
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .map(|(taxon, features)| UnresolvedTaxon {
                taxon: taxon.to_owned(),
                features,
            })
            .collect(),
    };
    Ok((features, record))
}

/// Loads the biological sample lineages of every feature from sample metadata and either an MZmine quantification table or a Picoto batch bundle.
///
/// Only metadata rows whose `sample_type` is `sample`, or every row when the column is absent, contribute a lineage. A feature occurs in a file when its intensity cell holds a finite number above zero.
///
/// # Errors
///
/// Returns an error when an input cannot be read or parsed, lacks a required column, holds an invalid intensity or a duplicate feature or sample filename, or when both an MZmine table and a bundle are given. For a bundle, also when `matrix.tsv` names an acquisition that `provenance.json` lacks, or an acquisition filename is absent from the metadata.
pub fn load_feature_taxonomy(
    sources: &FeatureTaxonomySources,
    lotus: &LotusMetadataIndex,
) -> Result<FeatureTaxonomyIndex, String> {
    let metadata = read_metadata(sources, lotus)?;
    let mzmine = sources.quant_csv_text.is_some() || sources.quant_csv_path.is_some();
    let (features, bundle) = match sources.picoto_bundle_path.as_deref() {
        Some(_) if mzmine => {
            return Err(
                "provide either feature quantification or a Picoto bundle, not both".to_string(),
            );
        }
        Some(directory) => {
            let (features, record) = read_bundle(directory, &metadata)?;
            (features, Some(record))
        }
        None => (read_mzmine(sources, &metadata)?, None),
    };
    Ok(FeatureTaxonomyIndex {
        samples: metadata.lineages,
        features,
        bundle,
    })
}
