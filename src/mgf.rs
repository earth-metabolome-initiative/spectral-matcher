//! MGF parsing and native/wasm loading helpers.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Cursor};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc;

use mass_spectrometry::prelude::{GenericSpectrum, SpectrumAlloc, SpectrumMut};
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;

use crate::api::MissingPrecursorMz;
use crate::model::{LoadedSpectra, ParseStats, SpectrumMetadata, SpectrumRecord};

#[derive(Clone, Debug)]
struct ParsedSpectrum {
    raw_name: String,
    feature_id: Option<String>,
    scans: Option<String>,
    filename: Option<String>,
    source_scan_usi: Option<String>,
    featurelist_feature_id: Option<String>,
    headers: BTreeMap<String, String>,
    precursor_mz: f64,
    peaks: Vec<(f64, f64)>,
}

/// Messages produced by the native threaded MGF loader.
#[cfg(not(target_arch = "wasm32"))]
pub enum NativeLoadMessage {
    Finished(LoadedSpectra),
    Failed(String),
}

/// Handle used to poll progress from the native threaded MGF loader.
#[cfg(not(target_arch = "wasm32"))]
pub struct NativeLoadHandle {
    total_bytes: u64,
    processed_bytes: Arc<AtomicU64>,
    accepted: Arc<AtomicUsize>,
    ions_blocks: Arc<AtomicUsize>,
    rx: mpsc::Receiver<NativeLoadMessage>,
}

#[cfg(not(target_arch = "wasm32"))]
impl NativeLoadHandle {
    /// Returns the total size of the input file in bytes.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// Returns the latest processed byte count reported by the parser thread.
    #[must_use]
    pub fn processed_bytes(&self) -> u64 {
        self.processed_bytes.load(Ordering::Relaxed)
    }

    /// Returns the number of accepted spectra seen so far.
    #[must_use]
    pub fn accepted(&self) -> usize {
        self.accepted.load(Ordering::Relaxed)
    }

    /// Returns the number of `BEGIN IONS` blocks seen so far.
    #[must_use]
    pub fn ions_blocks(&self) -> usize {
        self.ions_blocks.load(Ordering::Relaxed)
    }

    /// Non-blocking poll for a completed load result.
    #[must_use]
    pub fn try_recv(&self) -> Option<NativeLoadMessage> {
        self.rx.try_recv().ok()
    }
}

/// Loads and parses an MGF file from disk.
///
/// # Errors
///
/// Returns an error when the file cannot be opened, and in the cases listed for [`load_mgf_bytes`].
#[cfg(not(target_arch = "wasm32"))]
pub fn load_mgf_path(
    path: &Path,
    identifier: &str,
    min_peaks: usize,
    max_peaks: usize,
) -> Result<LoadedSpectra, String> {
    load_mgf_path_with_policy(
        path,
        identifier,
        min_peaks,
        max_peaks,
        MissingPrecursorMz::Reject,
    )
}

/// Loads and parses an MGF file from disk with explicit missing-precursor handling.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn load_mgf_path_with_policy(
    path: &Path,
    identifier: &str,
    min_peaks: usize,
    max_peaks: usize,
    missing_precursor_policy: MissingPrecursorMz,
) -> Result<LoadedSpectra, String> {
    use std::fs::File;
    use std::io::BufReader;

    let file = File::open(path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    let (parsed, stats) = parse_mgf_reader_local(
        BufReader::new(file),
        min_peaks,
        max_peaks,
        missing_precursor_policy,
    )?;
    let spectra = to_records(parsed, identifier)?;
    ensure_unique_spectrum_ids(&spectra)?;
    Ok(LoadedSpectra {
        source_label: path.display().to_string(),
        spectra,
        stats,
    })
}

/// Starts a background MGF load and exposes progress through a [`NativeLoadHandle`].
///
/// # Errors
///
/// Returns an error when the file cannot be inspected or opened. Parse errors arrive later through the handle.
#[cfg(not(target_arch = "wasm32"))]
pub fn start_native_mgf_load(
    path: &Path,
    identifier: &str,
    min_peaks: usize,
    max_peaks: usize,
) -> Result<NativeLoadHandle, String> {
    start_native_mgf_load_with_policy(
        path,
        identifier,
        min_peaks,
        max_peaks,
        MissingPrecursorMz::Reject,
    )
}

/// Starts a background MGF load with explicit missing-precursor handling.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn start_native_mgf_load_with_policy(
    path: &Path,
    identifier: &str,
    min_peaks: usize,
    max_peaks: usize,
    missing_precursor_policy: MissingPrecursorMz,
) -> Result<NativeLoadHandle, String> {
    use std::fs::File;
    use std::io::BufReader;

    let identifier = identifier.to_string();
    let source_label = path.display().to_string();
    let total_bytes = std::fs::metadata(path)
        .map_err(|err| format!("cannot stat {}: {err}", path.display()))?
        .len();
    let file = File::open(path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    let processed_bytes = Arc::new(AtomicU64::new(0));
    let accepted = Arc::new(AtomicUsize::new(0));
    let ions_blocks = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::channel();

    let progress_bytes = Arc::clone(&processed_bytes);
    let progress_accepted = Arc::clone(&accepted);
    let progress_ions = Arc::clone(&ions_blocks);

    std::thread::spawn(move || {
        let reader = BufReader::new(file);
        let (parsed, stats) = match parse_mgf_reader_local_with_progress(
            reader,
            min_peaks,
            max_peaks,
            missing_precursor_policy,
            |processed, stats| {
                progress_bytes.store(processed.min(total_bytes), Ordering::Relaxed);
                progress_accepted.store(stats.accepted, Ordering::Relaxed);
                progress_ions.store(stats.ions_blocks, Ordering::Relaxed);
            },
        ) {
            Ok(result) => result,
            Err(err) => {
                let _ = tx.send(NativeLoadMessage::Failed(err));
                return;
            }
        };

        let spectra = match to_records(parsed, &identifier) {
            Ok(spectra) => spectra,
            Err(err) => {
                let _ = tx.send(NativeLoadMessage::Failed(err));
                return;
            }
        };
        if let Err(err) = ensure_unique_spectrum_ids(&spectra) {
            let _ = tx.send(NativeLoadMessage::Failed(err));
            return;
        }

        progress_bytes.store(total_bytes, Ordering::Relaxed);
        progress_accepted.store(stats.accepted, Ordering::Relaxed);
        progress_ions.store(stats.ions_blocks, Ordering::Relaxed);

        let _ = tx.send(NativeLoadMessage::Finished(LoadedSpectra {
            source_label,
            spectra,
            stats,
        }));
    });

    Ok(NativeLoadHandle {
        total_bytes,
        processed_bytes,
        accepted,
        ions_blocks,
        rx,
    })
}

/// Loads and parses MGF data from in-memory bytes.
///
/// # Errors
///
/// Returns an error when a line cannot be read, when a kept spectrum lacks the `identifier` header or has it empty, when two kept spectra share an identifier, or when a spectrum cannot be built from its peaks.
pub fn load_mgf_bytes(
    source_label: &str,
    bytes: &[u8],
    identifier: &str,
    min_peaks: usize,
    max_peaks: usize,
) -> Result<LoadedSpectra, String> {
    load_mgf_bytes_with_policy(
        source_label,
        bytes,
        identifier,
        min_peaks,
        max_peaks,
        MissingPrecursorMz::Reject,
    )
}

/// Loads and parses MGF data from bytes with explicit missing-precursor handling.
pub(crate) fn load_mgf_bytes_with_policy(
    source_label: &str,
    bytes: &[u8],
    identifier: &str,
    min_peaks: usize,
    max_peaks: usize,
    missing_precursor_policy: MissingPrecursorMz,
) -> Result<LoadedSpectra, String> {
    let (parsed, stats) = parse_mgf_reader_local(
        Cursor::new(bytes),
        min_peaks,
        max_peaks,
        missing_precursor_policy,
    )?;
    let spectra = to_records(parsed, identifier)?;
    ensure_unique_spectrum_ids(&spectra)?;
    Ok(LoadedSpectra {
        source_label: source_label.to_string(),
        spectra,
        stats,
    })
}

fn selected_spectrum_id(spec: &ParsedSpectrum, identifier: &str) -> Result<String, String> {
    let value = spec
        .headers
        .get(identifier)
        .map(String::as_str)
        .ok_or_else(|| {
            format!(
                "missing required spectrum identifier header {identifier} for spectrum '{}'",
                spec.raw_name
            )
        })?;

    if value.is_empty() {
        return Err(format!(
            "empty required spectrum identifier header {identifier} for spectrum '{}'",
            spec.raw_name
        ));
    }

    Ok(value.to_string())
}

/// Starts a browser-side file load for wasm callers.
///
/// # Errors
///
/// The outer result is always `Ok`. The promise resolves to an error when the browser cannot read the file, and in the cases listed for [`load_mgf_bytes`].
#[cfg(target_arch = "wasm32")]
pub fn load_mgf_file_for_wasm(
    source_label: &str,
    file: web_sys::File,
    identifier: &str,
    min_peaks: usize,
    max_peaks: usize,
) -> Result<poll_promise::Promise<Result<LoadedSpectra, String>>, String> {
    use wasm_bindgen_futures::JsFuture;

    let source_label = source_label.to_string();
    let identifier = identifier.to_string();
    Ok(poll_promise::Promise::spawn_local(async move {
        let array_buffer = JsFuture::from(file.array_buffer())
            .await
            .map_err(|err| format!("failed to read file: {err:?}"))?;
        let bytes = js_sys::Uint8Array::new(&array_buffer).to_vec();
        load_mgf_bytes(&source_label, &bytes, &identifier, min_peaks, max_peaks)
    }))
}

/// Parses an MGF reader without surfacing intermediate progress.
fn parse_mgf_reader_local<R: BufRead>(
    reader: R,
    min_peaks: usize,
    max_peaks: usize,
    missing_precursor_policy: MissingPrecursorMz,
) -> Result<(Vec<ParsedSpectrum>, ParseStats), String> {
    parse_mgf_reader_local_with_progress(
        reader,
        min_peaks,
        max_peaks,
        missing_precursor_policy,
        |_, _| {},
    )
}

/// Parses an MGF reader while reporting processed-byte progress.
fn parse_mgf_reader_local_with_progress<R: BufRead, F: FnMut(u64, ParseStats)>(
    mut reader: R,
    min_peaks: usize,
    max_peaks: usize,
    missing_precursor_policy: MissingPrecursorMz,
    mut on_progress: F,
) -> Result<(Vec<ParsedSpectrum>, ParseStats), String> {
    let mut spectra = Vec::new();
    let mut stats = ParseStats::default();
    let mut name: Option<String> = None;
    let mut title: Option<String> = None;
    let mut compound_name: Option<String> = None;
    let mut featurelist_feature_id: Option<String> = None;
    let mut feature_id: Option<String> = None;
    let mut source_scan_usi: Option<String> = None;
    let mut scans: Option<String> = None;
    let mut filename: Option<String> = None;
    let mut headers = BTreeMap::new();
    let mut precursor_mz: Option<f64> = None;
    let mut peaks: Vec<(f64, f64)> = Vec::new();
    let mut in_ions = false;
    let mut line = String::new();
    let mut processed_bytes = 0_u64;

    loop {
        line.clear();
        let bytes_read = reader
            .read_line(&mut line)
            .map_err(|err| format!("failed to read line: {err}"))?;
        if bytes_read == 0 {
            break;
        }
        processed_bytes = processed_bytes.saturating_add(bytes_read as u64);
        let line = line.trim();

        if line == "BEGIN IONS" {
            stats.ions_blocks += 1;
            name = None;
            title = None;
            compound_name = None;
            featurelist_feature_id = None;
            feature_id = None;
            source_scan_usi = None;
            scans = None;
            filename = None;
            headers.clear();
            precursor_mz = None;
            peaks.clear();
            in_ions = true;
        } else if line == "END IONS" {
            // An explicit MS level identifies the spectrum type, independently of
            // precursor/name checks and peak-count limits. Legacy MGFs omit it.
            if headers.get("MSLEVEL").is_some_and(|level| level != "2") {
                stats.dropped_non_ms2 += 1;
                in_ions = false;
                on_progress(processed_bytes, stats);
                continue;
            }
            let raw_name = preferred_name(
                &name,
                &title,
                &compound_name,
                &feature_id,
                &featurelist_feature_id,
                &source_scan_usi,
                &scans,
            );
            let precursor_mz = match (precursor_mz.take(), missing_precursor_policy) {
                (Some(pmz), _) => Some(pmz),
                (None, MissingPrecursorMz::Reject) => None,
                (None, MissingPrecursorMz::UseZero) => Some(0.0),
                (None, MissingPrecursorMz::HighestMz) => {
                    peaks.iter().map(|(mz, _)| *mz).max_by(f64::total_cmp)
                }
            };
            match (raw_name, precursor_mz) {
                (None, _) => {
                    stats.dropped_missing_name += 1;
                }
                (Some(_), None) => {
                    stats.dropped_missing_precursor_mz += 1;
                }
                (Some(_), Some(_)) if peaks.len() < min_peaks => {
                    stats.dropped_too_few_peaks += 1;
                }
                (Some(_), Some(_)) if peaks.len() > max_peaks => {
                    stats.dropped_too_many_peaks += 1;
                }
                (Some(raw_name), Some(pmz)) => {
                    peaks.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                    if peaks.windows(2).any(|pair| pair[0].0 == pair[1].0) {
                        stats.dropped_duplicate_mz += 1;
                    } else {
                        spectra.push(ParsedSpectrum {
                            raw_name,
                            feature_id: feature_id.clone(),
                            scans: scans.clone(),
                            filename: filename.clone(),
                            source_scan_usi: source_scan_usi.clone(),
                            featurelist_feature_id: featurelist_feature_id.clone(),
                            headers: headers.clone(),
                            precursor_mz: pmz,
                            peaks: std::mem::take(&mut peaks),
                        });
                        stats.accepted += 1;
                    }
                }
            }
            in_ions = false;
            on_progress(processed_bytes, stats);
        } else if in_ions {
            if let Some((key, val)) = line.split_once('=') {
                let key = key.trim().to_uppercase();
                let val = val.trim();
                headers.insert(key.clone(), val.to_string());
                match key.as_str() {
                    "NAME" => name = Some(val.to_string()),
                    "TITLE" => title = Some(val.to_string()),
                    "COMPOUND_NAME" => compound_name = Some(val.to_string()),
                    "FEATURELIST_FEATURE_ID" => featurelist_feature_id = Some(val.to_string()),
                    "FEATURE_ID" => feature_id = Some(val.to_string()),
                    "FILENAME" => filename = Some(val.to_string()),
                    "SOURCE_SCAN_USI" => source_scan_usi = Some(val.to_string()),
                    "SCANS" => scans = Some(val.to_string()),
                    "PEPMASS" | "PRECURSOR_MZ" => {
                        if let Some(first) = val.split_whitespace().next()
                            && let Ok(mz) = first.parse::<f64>()
                        {
                            precursor_mz = Some(mz);
                        }
                    }
                    _ => {}
                }
            } else if line.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                let mut parts = line.split_whitespace();
                if let (Some(mz), Some(intensity)) = (parts.next(), parts.next())
                    && let (Ok(mz), Ok(intensity)) = (mz.parse::<f64>(), intensity.parse::<f64>())
                {
                    if intensity > 0.0 {
                        peaks.push((mz, intensity));
                    } else {
                        stats.dropped_nonpositive_intensity_peaks += 1;
                    }
                }
            }
        }
    }

    on_progress(processed_bytes, stats);
    Ok((spectra, stats))
}

fn preferred_name(
    name: &Option<String>,
    title: &Option<String>,
    compound_name: &Option<String>,
    feature_id: &Option<String>,
    featurelist_feature_id: &Option<String>,
    source_scan_usi: &Option<String>,
    scans: &Option<String>,
) -> Option<String> {
    name.clone()
        .or_else(|| title.clone())
        .or_else(|| compound_name.clone())
        .or_else(|| feature_id.clone())
        .or_else(|| featurelist_feature_id.clone())
        .or_else(|| source_scan_usi.clone())
        .or_else(|| scans.clone())
}

fn sanitize_name(raw_name: &str) -> String {
    let mut name = raw_name.to_string();
    name = name.trim_matches('"').trim_matches('\'').to_string();

    let name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();

    let mut result = String::new();
    let mut prev_underscore = true;
    for c in name.chars() {
        if c == '_' {
            if !prev_underscore {
                result.push('_');
            }
            prev_underscore = true;
        } else {
            result.push(c);
            prev_underscore = false;
        }
    }
    let result = result.trim_end_matches('_').to_string();

    if result.starts_with(|c: char| c.is_ascii_digit()) {
        format!("n{result}")
    } else {
        result
    }
}

fn parsed_spectrum_to_record(
    idx: usize,
    spec: ParsedSpectrum,
    identifier: &str,
) -> Result<SpectrumRecord, String> {
    let spectrum_id = selected_spectrum_id(&spec, identifier)?;
    let spectrum_precursor_mz = if spec.precursor_mz > 0.0 {
        spec.precursor_mz
    } else {
        1.0
    };
    let mut spectrum = GenericSpectrum::with_capacity(spectrum_precursor_mz, spec.peaks.len())
        .map_err(|err| format!("failed to create spectrum capacity: {err:?}"))?;
    for (mz, intensity) in &spec.peaks {
        spectrum
            .add_peak(*mz, *intensity)
            .map_err(|err| format!("failed to add peak: {err:?}"))?;
    }

    let mut label = sanitize_name(&spec.raw_name);
    if label.is_empty() {
        label = format!("spectrum_{idx}");
    }

    Ok(SpectrumRecord {
        meta: SpectrumMetadata {
            id: idx,
            spectrum_id,
            label,
            raw_name: spec.raw_name,
            feature_id: spec.feature_id,
            scans: spec.scans,
            filename: spec.filename,
            source_scan_usi: spec.source_scan_usi,
            featurelist_feature_id: spec.featurelist_feature_id,
            headers: spec.headers,
            precursor_mz: spec.precursor_mz,
            num_peaks: spec.peaks.len(),
        },
        peaks: Arc::new(spec.peaks),
        spectrum: Arc::new(spectrum),
        payload: (),
    })
}

fn ensure_unique_spectrum_ids(records: &[SpectrumRecord]) -> Result<(), String> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for record in records {
        let spectrum_id = record.meta.spectrum_id.as_str();
        if spectrum_id.is_empty() {
            return Err(format!(
                "spectrum {} resolved to an empty spectrum_id",
                record.meta.id
            ));
        }
        if let Some(previous) = seen.insert(spectrum_id, record.meta.id) {
            return Err(format!(
                "duplicate spectrum_id '{spectrum_id}' in input MGF (records {previous} and {})",
                record.meta.id
            ));
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn to_records(
    parsed: Vec<ParsedSpectrum>,
    identifier: &str,
) -> Result<Vec<SpectrumRecord>, String> {
    parsed
        .into_par_iter()
        .enumerate()
        .map(|(idx, spec)| parsed_spectrum_to_record(idx, spec, identifier))
        .collect()
}

#[cfg(target_arch = "wasm32")]
fn to_records(
    parsed: Vec<ParsedSpectrum>,
    identifier: &str,
) -> Result<Vec<SpectrumRecord>, String> {
    parsed
        .into_iter()
        .enumerate()
        .map(|(idx, spec)| parsed_spectrum_to_record(idx, spec, identifier))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::load_mgf_bytes;

    #[test]
    fn preserves_arbitrary_headers_with_normalized_keys() {
        let input = br"
BEGIN IONS
name=Example
Adduct=[M+H]+
custom_field=abc
PEPMASS=123.45
10 100
20 50
END IONS
";

        let loaded = load_mgf_bytes("test.mgf", input, "NAME", 2, 100).expect("mgf should parse");
        let meta = &loaded.spectra[0].meta;
        assert_eq!(meta.headers.get("NAME"), Some(&"Example".to_string()));
        assert_eq!(meta.headers.get("ADDUCT"), Some(&"[M+H]+".to_string()));
        assert_eq!(meta.headers.get("CUSTOM_FIELD"), Some(&"abc".to_string()));
        assert_eq!(meta.headers.get("PEPMASS"), Some(&"123.45".to_string()));
    }

    #[test]
    fn keeps_fixed_fields_alongside_headers() {
        let input = br"
BEGIN IONS
TITLE=Title A
FEATURE_ID=feat-1
FEATURELIST_FEATURE_ID=featlist-2
SCANS=42
FILENAME=file.mgf
SOURCE_SCAN_USI=mzspec:abc
PRECURSOR_MZ=321.0
10 100
20 50
END IONS
";

        let loaded =
            load_mgf_bytes("test.mgf", input, "FEATURE_ID", 2, 100).expect("mgf should parse");
        let meta = &loaded.spectra[0].meta;
        assert_eq!(meta.raw_name, "Title A");
        assert_eq!(meta.spectrum_id, "feat-1");
        assert_eq!(meta.feature_id.as_deref(), Some("feat-1"));
        assert_eq!(meta.featurelist_feature_id.as_deref(), Some("featlist-2"));
        assert_eq!(meta.scans.as_deref(), Some("42"));
        assert_eq!(meta.filename.as_deref(), Some("file.mgf"));
        assert_eq!(meta.source_scan_usi.as_deref(), Some("mzspec:abc"));
    }

    #[test]
    fn rejects_duplicate_spectrum_ids() {
        let input = br"
BEGIN IONS
FEATURE_ID=dup
PEPMASS=100
10 100
END IONS
BEGIN IONS
FEATURE_ID=dup
PEPMASS=101
20 50
END IONS
";

        let Err(err) = load_mgf_bytes("test.mgf", input, "FEATURE_ID", 1, 100) else {
            panic!("duplicate ids should fail")
        };
        assert!(err.contains("duplicate spectrum_id 'dup'"));
    }

    #[test]
    fn paired_ms1_does_not_mask_duplicate_ms2_feature_ids() {
        let input = concat!(
            "BEGIN IONS\nFEATURE_ID=dup\nMSLEVEL=1\nPEPMASS=100\n10 100\n20 80\n30 60\n40 40\n50 20\nEND IONS\n",
            "BEGIN IONS\nFEATURE_ID=dup\nMSLEVEL=2\nPEPMASS=100\n10 100\n20 80\n30 60\n40 40\n50 20\nEND IONS\n",
            "BEGIN IONS\nFEATURE_ID=dup\nMSLEVEL=2\nPEPMASS=100\n10 100\n20 80\n30 60\n40 40\n50 20\nEND IONS\n",
        );
        let Err(err) = load_mgf_bytes("duplicate.mgf", input.as_bytes(), "FEATURE_ID", 5, 100)
        else {
            panic!("duplicate MS2 ids should fail")
        };
        assert!(err.contains("duplicate spectrum_id 'dup'"));
    }

    #[test]
    fn ms2_only_and_unmarked_mgfs_remain_eligible() {
        for level in ["MSLEVEL=2\n", ""] {
            let input = format!(
                "BEGIN IONS\nFEATURE_ID=single\n{level}PEPMASS=100\n10 100\n20 80\n30 60\n40 40\n50 20\nEND IONS\n"
            );
            let loaded = load_mgf_bytes("single.mgf", input.as_bytes(), "FEATURE_ID", 5, 100)
                .expect("MS2-only and legacy inputs parse");
            assert_eq!(loaded.stats.accepted, 1);
            assert_eq!(loaded.stats.dropped_non_ms2, 0);
            assert_eq!(loaded.spectra[0].meta.spectrum_id, "single");
        }
    }
}
