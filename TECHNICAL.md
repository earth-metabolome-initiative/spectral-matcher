# spectral-matcher technical guide

Rust crate and CLI for:

- building spectral networks from MGF files
- running spectral-library matching against external MGF libraries
- serving those operations over a local HTTP API for `spectral-network-gui`

Run the examples from the repository root; relative paths in configs are resolved from the working directory. The repository ignores `fixtures/`, `data/`, and `databases/`; supply your own input MGF at the example path or change `input_mgf` / `query_mgf` accordingly. Download the ISDB library with `cargo run -- db download isdb_lotus_pos_energysum` to create `databases/isdb_lotus_pos_energySum.mgf`.

The tracked `config/*.toml` files are portable examples with distinct datasets and scoring settings, not bundled input datasets. Their taxonomy-enabled search jobs additionally require a LOTUS metadata CSV at `data/lotus/230106_frozen_metadata.csv` (or an edited `lotus_csv` path) and network access for OTOL validation. If you do not need taxonomic reranking, omit `[jobs.taxonomy]` from your own config.

## Build

From the repository root:

```bash
cargo build
cargo test
```

## CLI Overview

The CLI supports these commands:

```bash
cargo run -- serve
cargo run -- network --config path/to/network.toml
cargo run -- search --config path/to/search.toml
cargo run -- consensus --config path/to/consensus.toml
cargo run -- import-sirius --config path/to/sirius.toml
cargo run -- rank-sirius --config path/to/rank.toml
cargo run -- metrics
cargo run -- db list
cargo run -- db download <database-id>
```

Important: the `network` and `search` commands are config-file driven. They do not accept MGF paths directly on the command line.

The CLI does not currently provide `--help`; use this command list and `cargo run -- metrics` for supported metric names.

To see the currently supported similarity metrics and their meanings:

```bash
cargo run -- metrics
```

This prints the valid `metric = "..."` values for both network and search configs.

To list and download curated spectral databases:

```bash
cargo run -- db list
cargo run -- db download all_gnps_no_propogated
cargo run -- db download isdb_lotus_pos_energysum
```

The downloader shows a colored progress bar for interactive terminals and writes the selected MGF into `databases/` by default. Use `--output-dir data/libraries` to choose another location, then update `library_mgf` in your config.

## Run The Local Matcher Service

This is only needed if you want `spectral-network-gui` to submit jobs to the matcher service directly.

```bash
cargo run -- serve
```

By default the service binds to `127.0.0.1:8787`.

## Build A Spectral Network

For a network example, save this config as `config/network.guide.local.toml` after supplying an MGF at the named fixture path (or changing `input_mgf`):

```toml
output_dir = "out"

[[jobs]]
name = "mapp_batch_00231"
input_mgf = "fixtures/mapp_batch_00231.mgf"

[jobs.parse]
# Original spectrum field reused verbatim as the canonical exported identifier.
identifier = "FEATURE_ID"

[jobs.build.compute]
# Spectral similarity metric used to score spectrum pairs.
metric = "HungarianCosine"
# Fragment m/z tolerance in Dalton used during peak matching.
fragment_mz_tolerance = 0.2
# Exponent applied to fragment m/z while weighting peaks.
mz_power = 0.0
# Exponent applied to fragment intensity while weighting peaks.
intensity_power = 1.0
# Number of most intense peaks retained per spectrum for scoring.
top_n_peaks = 100

[jobs.build]
# Minimum similarity score required to keep an edge.
threshold = 0.7
# Minimum number of matched fragment peaks required to keep an edge.
min_matched_peaks = 4
# Maximum number of retained neighbors per node.
top_k = 10
```

Then run:

```bash
cargo run -- network --config config/network.guide.local.toml
```

Outputs:

- `out/mapp_batch_00231/network.json`
- `out/mapp_batch_00231/csv/nodes.csv`
- `out/mapp_batch_00231/csv/edges.csv`

With `output_dir = "out"`, the CLI derives output locations from each job `name`. For network jobs it writes `<output_dir>/<name>/network.json` and `<output_dir>/<name>/csv/`.

Notes:

- `threshold` is the minimum similarity score required to keep an edge.
- `min_matched_peaks` is the minimum number of fragment matches required to keep an edge.
- `top_k` is the maximum number of retained neighbors per node.
- `top_n_peaks` limits scoring to the most intense peaks per spectrum.
- The CLI can appear quiet while computing; for larger jobs that is expected.

### Picoto paired MGF inputs

Use Picoto's `*_sirius.mgf` directly as `input_mgf` for a network or `query_mgf` for a search. No special parse option is needed: blocks with `MSLEVEL=2` are scored; blocks with an explicit other `MSLEVEL` (including correlated-isotope `MSLEVEL=1`) are excluded **before** `min_peaks`, `max_peaks`, and duplicate-ID checks. Blocks without `MSLEVEL` remain eligible, so a search can use a Picoto query against an ordinary MGF library with the same `[jobs.parse]` configuration. Duplicate IDs among retained MS2 spectra still fail loading.

Keep `identifier = "FEATURE_ID"` to preserve the Picoto feature-list TSV join key. Network JSON `spectra[].meta` and search JSON `query_spectra[]` retain `feature_id`, `filename`, `scans`, and original `headers` such as `CHARGE` and `RTINSECONDS`. Across files, identify a feature by **source file plus feature ID**, not the feature ID alone. Search TSV `query_export_key` can use `FeatureId`; use search JSON metadata when the source filename, scan, retention time, or charge is also needed.

`parse_stats.dropped_non_ms2` counts explicitly non-MS2 blocks. `dropped_too_many_peaks` separately counts MS2 (or unmarked legacy) blocks exceeding `max_peaks` (default 1000); raise `max_peaks` in `[jobs.parse]` if those fragments are needed. The default `min_peaks` remains 5.

## Available Metrics

- `HungarianCosine`: exact cosine matching with Hungarian assignment; default and most robust.
- `LinearCosine`: linear-time cosine; requires well-separated peaks and errors otherwise.
- `ModifiedHungarianCosine`: precursor-shift-aware cosine using Hungarian assignment for analog-style matching.
- `ModifiedLinearCosine`: linear-time precursor-shift-aware cosine; requires well-separated peaks.
- `LinearEntropyWeighted`: spectral entropy similarity with intensity weighting after entropy preprocessing.
- `LinearEntropyUnweighted`: spectral entropy similarity without intensity weighting after entropy preprocessing.
- `ModifiedLinearEntropyWeighted`: precursor-shift-aware spectral entropy similarity with intensity weighting.
- `ModifiedLinearEntropyUnweighted`: precursor-shift-aware spectral entropy similarity without intensity weighting.

## Run Spectral Matching Against An External Library

To search the example query, supply `fixtures/mapp_batch_00231.mgf` and download the ISDB library into `databases/` as described above. A ranked library hit is candidate evidence, not proof that its molecule is present. The following example has no taxonomy reranking; the tracked `config/search.toml` and `config/search_legacy.toml` show optional taxonomy settings, which require a separately supplied LOTUS CSV.

Example config:

```toml
output_dir = "out"

[[jobs]]
name = "mapp_vs_isdb_lotus"
query_mgf = "fixtures/mapp_batch_00231.mgf"
library_mgf = "databases/isdb_lotus_pos_energySum.mgf"

[jobs.parse]
identifier = "FEATURE_ID"
library_identifier = "INCHIKEY"
min_peaks = 5
max_peaks = 1000

[jobs.search]
metric = "HungarianCosine"
precursor_mz_tolerance = 0.05
fragment_mz_tolerance = 0.2
mz_power = 0.0
intensity_power = 1.0
top_n_peaks = 150
min_matched_peaks = 3
min_similarity_threshold = 0.7
top_n = 20

[jobs.output]
query_key = "FeatureId"
```

Save this example as `config/search.guide.local.toml`, then run:

```bash
cargo run -- search --config config/search.guide.local.toml
```

Outputs:

- `out/mapp_vs_isdb_lotus/search.json`
- `out/mapp_vs_isdb_lotus/search.tsv`

With `output_dir = "out"`, the CLI derives search outputs as `<output_dir>/<name>/search.json` and `<output_dir>/<name>/search.tsv`.

When taxonomic reranking is requested, the hit's `matched_lotus_inchikey`, `matched_lotus_structure_wikidata`, `matched_lotus_reference_wikidata`, and `matched_lotus_reference_doi` in search JSON identify the **specific selected LOTUS biosource row** (when the optional CSV columns are available). The library hit's full InChIKey can differ from that row's full key because reranking joins on the first 14 InChIKey characters. A species-level bonus means a *related structure* has that recorded biosource, not that the library candidate's exact Wikidata item has a direct occurrence claim.

### Per-feature taxonomy for mixed-species MZmine batches

Do **not** set one `query` taxon for a batch containing multiple sample taxa. For `mapp_batch_00283`, use `mapp_batch_00283_iimn_gnps.mgf` as both the network input and the search query. Copy `config/search_feature_taxonomy.toml` to `config/search.00283.local.toml`, set its `query_mgf` to `../../../mapp-metabolomics-unit/sa2026-dbgi/docs/mapp_project_00050/mapp_batch_00283/results/mzmine/mapp_batch_00283_iimn_gnps.mgf`, and replace the two sample-data paths with:

```toml
[jobs.taxonomy]
lotus_csv = "data/lotus/230106_frozen_metadata.csv"
feature_quant_csv = "../../../mapp-metabolomics-unit/sa2026-dbgi/docs/mapp_project_00050/mapp_batch_00283/results/mzmine/mapp_batch_00283_iimn_gnps_quant.csv"
sample_metadata_csv = "../../../mapp-metabolomics-unit/sa2026-dbgi/docs/mapp_project_00050/mapp_batch_00283/results/mzmine/mapp_batch_00283_metadata.csv"
taxon_column = "field_taxon_name_unified"
```

Supply the LOTUS CSV separately and adjust paths for your checkout. Run `cargo run -- db download isdb_lotus_pos_energysum` if needed; the example already points `library_mgf` at the downloaded file. Run `cargo run -- search --config config/search.00283.local.toml` for the per-feature search. For the network, copy `config/network.toml` to `config/network.00283.local.toml`, set its `input_mgf` to the same MGF and its `name` to `mapp_batch_00283`, then run `cargo run -- network --config config/network.00283.local.toml`.

For each MGF `FEATURE_ID`, the search joins quantification `row ID`, takes **positive** `<filename>.mzML Peak area` values, and joins the filename (without the exact ` Peak area` suffix) to metadata `filename`. Rows with `sample_type` other than `sample` (QC and blanks) do not contribute. The metadata lineage uses `col_domain`, `col_kingdom`, `col_phylum`, `col_class`, `col_order`, `ATTRIBUTE_col_family`, `col_tribe`, `ATTRIBUTE_col_genus`, and `col_species`; when these are absent or empty, the configured `taxon_column` is resolved through LOTUS. Taxonomic score for a candidate is the **maximum deepest shared-rank score across that feature's contributing samples**, without abundance weighting; intensity decides only whether a sample contributes. This retains the matcher's rank score rather than copying the enhancer's count of matching ranks. A missing feature row, zero biological intensities, or unresolved taxonomy gets **no taxonomic bonus**, never a batch-wide fallback. A global `query` and feature sources are mutually exclusive; the legacy single-taxon search remains available for homogeneous queries.

The LOTUS, metadata and quantification tables are read as standard CSV, in which a quotation mark inside a cell is written twice and the cell is enclosed in quotation marks. The metadata table is read as tab separated instead when its header line contains a tab. A row with a line break inside a cell stops the search with its line number, because an unescaped quotation mark at the start of a cell merges the row with those after it. A LOTUS row whose number of cells differs from the header also stops the search.

### Per-feature taxonomy from a Picoto batch bundle

A batch written by `picoto batch` replaces the MZmine quantification table. Point `picoto_bundle` at the bundle directory and give the Picoto metadata table, which is tab separated, as `sample_metadata_csv`. Search the bundle's `batch_ms2.mgf` with `identifier = "FEATURE_ID"`.

```toml
[jobs.taxonomy]
lotus_csv = "data/lotus/230106_frozen_metadata.csv"
picoto_bundle = "batch"
sample_metadata_csv = "metadata.tsv"
taxon_column = "source_taxon"
```

Only `matrix.tsv` and `provenance.json` are read from the bundle. A feature occurs in an acquisition when its `area.<acquisition_id>` cell holds a finite number above zero, and an empty cell is no occurrence. The `sources` of `provenance.json` give each acquisition's `filename`, which joins the metadata `filename`. From there the MZmine rules apply unchanged, including that only `sample` rows contribute a taxon. `feature_quant_csv` and `picoto_bundle` exclude each other.

The search stops when `matrix.tsv` has an `area.` column for an acquisition that `provenance.json` lacks, repeats a `batch_feature_id` or holds a value that is not a number, when an acquisition's filename is absent from the metadata, and when `provenance.json` has no `batch_digest`. The search JSON gains a `picoto_bundle` object with the configured `path`, the bundle's `batch_digest` and `unresolved_taxa`. That list holds each `sample` taxon of the bundle's acquisitions that LOTUS does not contain, as `taxon` with the number of `features` occurring in its acquisitions, sorted by taxon. Such a taxon gives no bonus and does not stop the search, and each is also named on standard error, so that a misspelt organism is visible.

After loading the network JSON in `spectral-network-gui`, use **Spectral Search → Load matcher search JSON** to inspect the feature-specific hits. The saved artifacts do not require `cargo run -- serve`.

Native searches use Rayon for spectral scoring and MGF record conversion. Hungarian library searches use a sorted precursor-m/z lookup, while Flash-backed linear cosine and entropy searches prune by `precursor_mz_tolerance` **inside** their indexes before fragment scoring. Indexed searches retain one scratch state per Rayon worker (plus a fallback slot) across task splits and successive files using the same prepared library; scoring progress still counts the logical pair total.

All file-based search metrics reuse the parsed and preprocessed library within one process; Flash-backed metrics also reuse their built similarity index. The one-library prepared cache is replaced when the canonical MGF path, file size/mtime, parse settings, metric computation settings, or precursor-m/z tolerance changes. LOTUS taxonomy metadata is cached separately and invalidated when its source changes. Restarting the process rebuilds both indexes. `RAYON_NUM_THREADS` caps the shared scoring pool, but the maximum hardware thread count is not necessarily fastest: compare elapsed times for representative searches at several settings, especially if other work runs concurrently.

If you need custom locations, you can still set explicit `output_json`, `output_tsv`, or `output_csv_dir` fields on individual jobs.

The TSV uses a compact query identity schema:

- `query_export_key`: the query identifier chosen by `query_key`
- `query_key_mode`: what that identifier represents, for example `FEATURE_ID`
- the remaining columns describe the ranked library hit

In the search and consensus TSV, a tab or line break inside a value is written as a space, so every record stays on one line. A value containing a quotation mark is enclosed in quotation marks with each inner one doubled, which pandas, polars and R read back exactly with their default settings. A reader that only splits on tabs sees those added quotation marks. The JSON artifacts carry the values unchanged.

Each parsed spectrum now carries a canonical `spectrum_id` in the JSON artifacts. This is the exact original value from the identifier field selected in `[jobs.parse]`, and it must be unique within each input MGF. Missing or duplicate selected identifiers now raise a parse error.

Parameter guidance:

- Start with `fragment_mz_tolerance = 0.2` unless you have a reason to tighten or relax fragment matching.
- `precursor_mz_tolerance = 0.05` is a reasonable first pass for precursor filtering.
- `top_n_peaks` optionally limits similarity scoring to the most intense peaks per spectrum.
- `min_matched_peaks = 3` avoids many weak accidental hits.
- `min_similarity_threshold = 0.7` is fairly strict. If you get too few hits, try `0.6` or `0.5`.
- `top_n = 20` keeps the best 20 matches per query spectrum.

## Merge Two Search Outputs Into One Consensus Annotation Per Query

Use this when you want one merged annotation per spectrum for GUI display, while still boosting molecules supported by multiple libraries.

Both search JSON inputs must already exist for the same queries; the example expects separate completed GNPS and ISDB searches. `config/consensus.toml` supplies these relative output paths but does not perform either search.

Example config:

```toml
output_dir = "out"

[[jobs]]
name = "mapp_gnps_isdb_consensus"
left_search_json = "out/mapp_vs_gnps_lotus/search.json"
right_search_json = "out/mapp_vs_isdb_lotus/search.json"
left_name = "gnps"
right_name = "isdb"

[jobs.merge]
top_k_per_library = 5
rrf_k = 10.0
consensus_bonus = 0.05
left_weight = 1.0
right_weight = 1.0

[jobs.output]
query_key = "FeatureId"
```

Then run:

```bash
cargo run -- consensus --config config/consensus.toml
```

Outputs:

- `out/mapp_gnps_isdb_consensus/consensus.json`
- `out/mapp_gnps_isdb_consensus/consensus.tsv`

Behavior:

- groups candidate annotations by short InChIKey
- keeps only the top `K` hits from each input artifact before merging
- applies reciprocal-rank fusion plus a cross-library consensus bonus
- emits one row per query spectrum
- preserves singleton winners when only one library supports the annotation

The merged JSON keeps provenance for each winning annotation, including the supporting libraries, best rank per input, representative structure metadata, and whether the agreement is exact-structure consensus or only short-InChIKey/scaffold consensus.

## Import SIRIUS structure candidates offline

Export **all hits** as `structure_identifications_all.tsv` from [SIRIUS 6](https://v6.docs.sirius-ms.io/io/#summary-files). A top-hit or top-k export omits candidates that the importer cannot recover. Create `submitted.tsv` from the IDs actually submitted in the same batch. Use a single column headed `mappingFeatureId` with one unique ID per row. Keep IDs as text, including leading zeros.

```toml
output_dir = "out"

[[jobs]]
name = "standards"
submitted_features_tsv = "submitted.tsv"
structures_tsv = "structure_identifications_all.tsv"
```

Run `spectral-matcher import-sirius --config sirius.toml` from the directory containing the inputs. Read `out/standards/candidates.json` or set `output_json` on the job to choose a path. The `features` object maps each submitted ID to its list of structures in source order. Each structure contains the numeric `structurePerIdRank` and the source text of `CSI:FingerIDScore`, `InChIkey2D` and `formulaId`. Keeping scores as text preserves the reported decimal precision. Additional columns are ignored.

The summary is read as tab-separated text in which a quotation mark is ordinary data, as SIRIUS writes it. A `--quote-strings` export is also accepted. A text value containing a tab cannot be told apart from its neighbours and stops the import with the record number and field counts.

A submitted ID with no returned structures maps to `[]`, including when the summary contains only its header. This does not establish whether the SIRIUS job succeeded. Unsubmitted IDs are absent. A missing summary, duplicate submitted ID, submitted ID containing a line break, or candidate with a blank or unsubmitted ID causes an input error. Check the submission record against the original batch before retrying.

## Rank imported SIRIUS candidates with LOTUS occurrences

`rank-sirius` orders the candidates of each imported feature with the LOTUS occurrence bonus that `search` applies to library hits. The order is an experimental prioritisation and makes no claim about identification accuracy.

```toml
candidates_json = "out/standards/candidates.json"
lotus_csv = "data/lotus/230106_frozen_metadata.csv"
source_taxa_tsv = "source_taxa.tsv"
output_json = "out/standards/lotus_ranked.json"
```

The file describes one job. `candidates_json`, `lotus_csv` and `output_json` are required, and the source taxa come from `source_taxa_tsv` or from a Picoto bundle as described below. `source_taxa.tsv` is tab-separated with the header `mappingFeatureId` then `source_taxon` and at most one row per feature. Feature IDs are matched as exact text against the `features` keys of `candidates.json`. Each taxon is resolved through the LOTUS CSV without a network lookup, as an organism name, a Wikidata QID or a taxon name at any LOTUS rank. Leave a feature out of the table when no source organism applies to it, as for blank and QC spectra.

In place of `source_taxa_tsv`, a Picoto batch bundle gives each feature the taxa of the samples it occurs in, through the reader and rules that `search` applies to `picoto_bundle`. The two commands then agree on the source taxa of every feature. `taxon_column` defaults to `field_taxon_name_unified` as in `search`.

```toml
candidates_json = "out/standards/candidates.json"
lotus_csv = "data/lotus/230106_frozen_metadata.csv"
picoto_bundle = "batch"
sample_metadata_csv = "metadata.tsv"
taxon_column = "source_taxon"
output_json = "out/standards/lotus_ranked.json"
```

A feature occurring in samples of several taxa takes, for each candidate, the best occurrence across them. A candidate feature absent from `matrix.tsv` has no source taxon. A sample taxon that LOTUS does not contain gives no bonus, is named on standard error with the number of features it sources, and is listed in `picoto_bundle.unresolved_taxa` of the output, which also records the bundle `path` and `batch_digest`.

Run `spectral-matcher rank-sirius --config rank.toml`. The output repeats `features` unchanged and adds `lotus_order`, which maps each feature ID to its candidates in the experimental order. Every entry has these fields.

| Field | Content |
| --- | --- |
| `row` | zero-based index into the feature's `features` array |
| `structurePerIdRank` | native rank of that row |
| `rank_term` | spectral term in `[0, 1)` derived from the native order |
| `taxonomic_bonus` | integer score of the deepest rank shared with the source taxon, from 1 for domain to 10 for varietas, or 0 |
| `combined_score` | `rank_term` plus `taxonomic_bonus` |
| `matched_shared_rank`, `matched_organism_name`, `matched_organism_wikidata`, `matched_lotus_inchikey`, `matched_lotus_structure_wikidata`, `matched_lotus_reference_wikidata`, `matched_lotus_reference_doi` | the selected LOTUS biosource row, with the meaning these fields have in search JSON, or `null` |

Candidates are read in native order, by ascending `structurePerIdRank` with source order kept among equal ranks. Adjacent candidates whose `CSI:FingerIDScore` is the same decimal value form one score group, so `-80` and `-8e1` share a group. With `G` groups and zero-based group index `g`, `rank_term` is `(G - 1 - g) / G`. The bonus comes from the LOTUS occurrences of the candidate's `InChIkey2D` and is 0 for a feature without a source taxon and for a candidate without an occurrence. Candidates are sorted by descending bonus, then by score group, then by native order. A one-point bonus therefore outranks any spectral difference, and a feature without any bonus keeps its native order.

An occurrence in an organism that shares no rank with the source taxon is still reported, with `matched_shared_rank` set to `null` and a bonus of 0. Count species-level support on `matched_shared_rank`, never on the presence of an organism name.

The command stops before writing when a file is missing or malformed, when both or neither of `source_taxa_tsv` and `picoto_bundle` are given, when a bundle fails the checks that `search` applies, when the table names a feature ID absent from `candidates.json`, repeats a feature ID, leaves a taxon blank, gives a taxon that LOTUS does not contain or holds a value with a line break, and when a score reappears after a different score in native order. A ranked file is rejected as `candidates_json`.

## Load Results In spectral-network-gui

The GUI loads matcher JSON artifacts directly. It does not use the exported CSV files as input.

### Load A Network Build

1. Start the GUI.
2. Click `Load matcher network JSON`.
3. Select:

```text
out/mapp_batch_00231/network.json
```

### Load A Library Search Result

1. Start the GUI.
2. Click `Load matcher search JSON`.
3. Select:

```text
out/mapp_vs_isdb_lotus/search.json
```

Alternatively, you can start the matcher service with `cargo run -- serve` and let the GUI submit network/search jobs directly.

## Exported Network CSVs

When exporting a network:

- `nodes.csv` uses a single `node_id` column
- `node_id` is the selected canonical `spectrum_id`
- `edges.csv` uses the same exported identifiers in `source` and `target`

## Example configurations

Tracked templates in `config/` include `network.toml` (MGF at `data/fbmn.mgf`), `network_legacy.toml` (MGF at `fixtures/mapp_batch_00231.mgf`), `search.toml` (query at `data/mapp_batch_00249.mgf`), `search_legacy.toml` (query at `fixtures/mapp_batch_00231.mgf`), and `consensus.toml` (two completed searches under `out/`). Each file keeps its own metric and scoring settings. Place input files at the paths named in the template or copy it to `config/<name>.local.toml` and edit paths for your machine. Private `config/*.local.toml` files are ignored by git. For other downloaded libraries, update `library_mgf` to the downloaded filename; use `cargo run -- db list` to see available IDs.
