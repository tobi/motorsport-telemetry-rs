//! Bounded, opt-out discovery of Omatrack-compatible `TRACK.yml` metadata.

mod yaml;

use globset::GlobBuilder;
use motorsport_telemetry_core::MetadataMap;
use serde_json::Value;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use thiserror::Error;

const MAX_BYTES: u64 = 1_048_576;

/// Controls filesystem metadata discovery when opening a recording.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenOptions {
    /// Optional ancestor directory, inclusive, for parent `TRACK.yml` traversal.
    /// Without it only the recording's own directory is examined. Both paths
    /// are canonicalized; the root must be a directory containing the file.
    pub root_path: Option<PathBuf>,
    /// Ignore all external `TRACK.yml` files. Embedded metadata remains intact.
    /// An explicitly supplied root is still validated.
    pub ignore_track_yml: bool,
}

/// A metadata file or discovery boundary could not be used safely.
#[derive(Debug, Error)]
pub enum TrackMetadataError {
    /// A recording, root, or metadata path could not be accessed.
    #[error("{}: {source}", path.display())]
    Io {
        /// The failing path.
        path: PathBuf,
        /// The underlying filesystem error.
        #[source]
        source: io::Error,
    },
    /// The root does not contain the recording, or a metadata symlink escapes.
    #[error("{}: {message}", path.display())]
    Boundary {
        /// The path rejected by the boundary check.
        path: PathBuf,
        /// The failed requirement.
        message: String,
    },
    /// YAML, a matcher, or a recognized metadata field is malformed.
    #[error("{}: {message}", path.display())]
    Invalid {
        /// The `TRACK.yml` that failed validation.
        path: PathBuf,
        /// The parser or validation error (including the rule index).
        message: String,
    },
}

fn io_error(path: &Path, source: io::Error) -> TrackMetadataError {
    TrackMetadataError::Io {
        path: path.to_owned(),
        source,
    }
}
fn invalid(path: &Path, message: impl Into<String>) -> TrackMetadataError {
    TrackMetadataError::Invalid {
        path: path.to_owned(),
        message: message.into(),
    }
}
fn boundary(path: &Path, message: impl Into<String>) -> TrackMetadataError {
    TrackMetadataError::Boundary {
        path: path.to_owned(),
        message: message.into(),
    }
}

/// Ordered external metadata, kept separate from embedded recording metadata.
///
/// Apply layers in order, rather than flattening them first: an ancestor null
/// must mask embedded fields before a nearer object adds new fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackMetadataLayers {
    /// Root-to-leaf defaults, followed by matching rules from each file.
    /// Directory resolution includes defaults only. Control fields are removed.
    pub layers: Vec<MetadataMap>,
    /// One discovered `TRACK.yml` path per document read, in root-to-leaf order.
    /// Paths use canonical directories but retain a metadata symlink's name.
    /// Empty documents are included; missing documents are omitted.
    pub paths: Vec<PathBuf>,
}

impl TrackMetadataLayers {
    /// Apply each ordered layer to embedded or otherwise inherited metadata.
    pub fn apply_to(&self, metadata: &mut MetadataMap) {
        for layer in &self.layers {
            motorsport_telemetry_core::merge_metadata(metadata, layer);
        }
    }
}

/// Resolve external metadata for any existing regular recording file.
///
/// The recording's contents and format are never read or decoded; empty
/// discovery stubs, MOV and MKV videos are accepted. Canonical paths determine
/// containment and matcher paths. The target and any explicit root are checked
/// even when external metadata is disabled.
pub fn load_track_metadata(
    path: impl AsRef<Path>,
    options: &OpenOptions,
) -> Result<TrackMetadataLayers, TrackMetadataError> {
    let path = path.as_ref();
    let file = fs::canonicalize(path).map_err(|e| io_error(path, e))?;
    if !file.is_file() {
        return Err(invalid(path, "recording must be a regular file"));
    }
    let directory = file
        .parent()
        .ok_or_else(|| boundary(path, "recording has no parent directory"))?;
    let root = metadata_root(directory, options.root_path.as_deref())?;
    if options.ignore_track_yml {
        return Ok(TrackMetadataLayers::default());
    }
    resolve(directory, &root, Some(&file), false)
}

/// Resolve defaults for an existing directory, without a fictitious recording.
///
/// All rules in documents read are validated, but neither applied nor inherited
/// as metadata. `exclude_target` skips the target directory's own `TRACK.yml`,
/// for a folder editor's inherited defaults. Without an explicit ancestor root,
/// excluding the target yields no layers. Canonical target/root checks still
/// apply when metadata is disabled or the target is excluded.
pub fn load_track_directory_metadata(
    path: impl AsRef<Path>,
    options: &OpenOptions,
    exclude_target: bool,
) -> Result<TrackMetadataLayers, TrackMetadataError> {
    let path = path.as_ref();
    let directory = fs::canonicalize(path).map_err(|e| io_error(path, e))?;
    if !directory.is_dir() {
        return Err(boundary(path, "metadata target must be a directory"));
    }
    let root = metadata_root(&directory, options.root_path.as_deref())?;
    if options.ignore_track_yml {
        return Ok(TrackMetadataLayers::default());
    }
    resolve(&directory, &root, None, exclude_target)
}

/// Read and validate a single bounded JSON-compatible metadata document.
///
/// Preserves `schema`, `overrides`, and unknown keys for an editor to serialize;
/// does not resolve layers, traverse ancestors, or write anything. Empty/null
/// documents return an empty map. Every rule is validated with the same policy
/// as recording resolution. An explicit root must be an existing directory and
/// contain the canonical document. Without it, the document's containing
/// directory is the boundary; metadata symlinks cannot escape that boundary.
pub fn read_track_metadata_document(
    path: impl AsRef<Path>,
    root_path: Option<&Path>,
) -> Result<MetadataMap, TrackMetadataError> {
    let path = path.as_ref();
    let root = if let Some(root) = root_path {
        canonical_root(root)?
    } else {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::canonicalize(parent).map_err(|e| io_error(parent, e))?
    };
    let document = read_document(path, &root)?;
    let mut effective = MetadataMap::new();
    document_layers(&document, None, &[], &mut effective, path)?;
    Ok(document)
}

/// Existing facade opens retain their opt-out behavior before decoder opening.
pub(crate) fn load(
    path: &Path,
    options: &OpenOptions,
) -> Result<Vec<MetadataMap>, TrackMetadataError> {
    if options.ignore_track_yml && options.root_path.is_none() {
        return Ok(Vec::new());
    }
    Ok(load_track_metadata(path, options)?.layers)
}

fn canonical_root(root: &Path) -> Result<PathBuf, TrackMetadataError> {
    let canonical = fs::canonicalize(root).map_err(|e| io_error(root, e))?;
    if !canonical.is_dir() {
        return Err(boundary(root, "metadata root must be a directory"));
    }
    Ok(canonical)
}

fn metadata_root(
    directory: &Path,
    root_path: Option<&Path>,
) -> Result<PathBuf, TrackMetadataError> {
    let Some(root) = root_path else {
        return Ok(directory.to_owned());
    };
    let canonical = canonical_root(root)?;
    if !directory.starts_with(&canonical) {
        return Err(boundary(
            root,
            format!(
                "root_path must be an ancestor directory of {}",
                directory.display()
            ),
        ));
    }
    Ok(canonical)
}

fn resolve(
    directory: &Path,
    root: &Path,
    recording: Option<&Path>,
    exclude_target: bool,
) -> Result<TrackMetadataLayers, TrackMetadataError> {
    let directories: Vec<_> = directory
        .ancestors()
        .take_while(|p| p.starts_with(root))
        .filter(|p| !exclude_target || *p != directory)
        .collect();
    let folder_components: Vec<String> = directory
        .ancestors()
        .take_while(|p| p.starts_with(root))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
        .collect();
    let mut result = TrackMetadataLayers::default();
    let mut effective = MetadataMap::new();
    for dir in directories.into_iter().rev() {
        let yaml = dir.join("TRACK.yml");
        match fs::symlink_metadata(&yaml) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(io_error(&yaml, error)),
            Ok(_) => {}
        }
        let document = read_document(&yaml, root)?;
        let relative = recording
            .map(|file| file.strip_prefix(dir))
            .transpose()
            .map_err(|e| invalid(&yaml, e.to_string()))?;
        result.layers.extend(document_layers(
            &document,
            relative,
            &folder_components,
            &mut effective,
            &yaml,
        )?);
        result.paths.push(yaml);
    }
    Ok(result)
}

fn read_document(path: &Path, root: &Path) -> Result<MetadataMap, TrackMetadataError> {
    let target = fs::canonicalize(path).map_err(|e| io_error(path, e))?;
    if !target.starts_with(root) {
        return Err(boundary(
            path,
            format!(
                "TRACK.yml resolves outside metadata root {}",
                root.display()
            ),
        ));
    }
    if !target.is_file() {
        return Err(invalid(path, "TRACK.yml must be a regular file"));
    }
    let input = fs::File::open(&target).map_err(|e| io_error(path, e))?;
    let mut bytes = Vec::new();
    input
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io_error(path, e))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(invalid(path, "TRACK.yml exceeds 1 MiB"));
    }
    parse_document(&bytes, path)
}

fn parse_document(bytes: &[u8], path: &Path) -> Result<MetadataMap, TrackMetadataError> {
    match yaml::parse(bytes).map_err(|e| invalid(path, e))? {
        Value::Null => Ok(MetadataMap::new()),
        Value::Object(map) => Ok(map),
        _ => Err(invalid(path, "document must be a mapping")),
    }
}

fn document_layers(
    document: &MetadataMap,
    relative: Option<&Path>,
    folder_components: &[String],
    effective: &mut MetadataMap,
    yaml: &Path,
) -> Result<Vec<MetadataMap>, TrackMetadataError> {
    let mut defaults = document.clone();
    // Legacy schema is accepted but never projected onto effective metadata.
    defaults.remove("schema");
    let overrides = defaults.remove("overrides");
    validate_metadata(&defaults, yaml)?;
    motorsport_telemetry_core::merge_metadata(effective, &defaults);
    let mut layers = vec![defaults];
    let rules = match overrides {
        None => return Ok(layers),
        Some(Value::Array(rules)) => rules,
        _ => return Err(invalid(yaml, "overrides must be a sequence")),
    };
    for (index, rule) in rules.into_iter().enumerate() {
        let rule_name = format!("overrides[{}]", index + 1);
        let mut rule = rule
            .as_object()
            .cloned()
            .ok_or_else(|| invalid(yaml, format!("{rule_name} must be a mapping")))?;
        let pattern = rule.remove("match");
        let when = rule.remove("when");
        if pattern.is_none() && when.is_none() {
            return Err(invalid(yaml, format!("{rule_name} requires match or when")));
        }
        let metadata_val = rule.remove("metadata");
        let add_tags = rule.remove("add_tags");
        let remove_tags = rule.remove("remove_tags");
        if metadata_val.is_none() && add_tags.is_none() && remove_tags.is_none() {
            return Err(invalid(
                yaml,
                format!("{rule_name} requires metadata, add_tags, or remove_tags"),
            ));
        }
        if !rule.is_empty() {
            return Err(invalid(
                yaml,
                format!(
                    "{rule_name} only accepts match, when, metadata, add_tags, and remove_tags"
                ),
            ));
        }

        let mut metadata = match metadata_val {
            None => MetadataMap::new(),
            Some(Value::Object(map)) => map,
            Some(_) => {
                return Err(invalid(
                    yaml,
                    format!("{rule_name}.metadata must be a mapping"),
                ))
            }
        };
        metadata.remove("schema");
        if metadata.contains_key("overrides") {
            return Err(invalid(
                yaml,
                format!("{rule_name} cannot contain nested overrides"),
            ));
        }
        validate_metadata(&metadata, yaml)?;

        let add_list = parse_tag_list(add_tags.as_ref(), yaml, &format!("{rule_name}.add_tags"))?;
        let remove_list = parse_tag_list(
            remove_tags.as_ref(),
            yaml,
            &format!("{rule_name}.remove_tags"),
        )?;

        // Always validate both match and when even if one does not match.
        let path_ok = match &pattern {
            Some(pat) => matches_path(pat, relative, yaml, &rule_name)?,
            None => relative.is_some(),
        };
        let when_ok = match &when {
            Some(cond) => matches_when(
                cond,
                relative,
                folder_components,
                effective,
                yaml,
                &rule_name,
            )?,
            None => true,
        };

        if path_ok && when_ok {
            if !add_list.is_empty() || !remove_list.is_empty() {
                let mut current_tags = extract_tags(effective);
                if let Some(Value::Array(explicit)) = metadata.get("tags") {
                    current_tags = explicit
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                }
                for tag in &add_list {
                    if !current_tags.iter().any(|existing| existing == tag) {
                        current_tags.push(tag.clone());
                    }
                }
                if !remove_list.is_empty() {
                    current_tags.retain(|existing| !remove_list.iter().any(|r| r == existing));
                }
                metadata.insert(
                    "tags".to_owned(),
                    Value::Array(current_tags.into_iter().map(Value::String).collect()),
                );
            }
            motorsport_telemetry_core::merge_metadata(effective, &metadata);
            layers.push(metadata);
        }
    }
    Ok(layers)
}

fn parse_tag_list(
    value: Option<&Value>,
    yaml: &Path,
    label: &str,
) -> Result<Vec<String>, TrackMetadataError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let items: Vec<&Value> = match value {
        Value::String(_) => vec![value],
        Value::Array(arr) => arr.iter().collect(),
        _ => {
            return Err(invalid(
                yaml,
                format!("{label} must be a string or list of strings"),
            ))
        }
    };
    let mut tags = Vec::with_capacity(items.len());
    for item in items {
        let text = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid(yaml, format!("{label} must contain non-empty strings")))?;
        tags.push(text.to_owned());
    }
    Ok(tags)
}

fn extract_tags(map: &MetadataMap) -> Vec<String> {
    match map.get("tags") {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn matches_when(
    condition: &Value,
    relative: Option<&Path>,
    folder_components: &[String],
    effective: &MetadataMap,
    yaml: &Path,
    rule: &str,
) -> Result<bool, TrackMetadataError> {
    let map = condition
        .as_object()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| invalid(yaml, format!("{rule}.when must be a non-empty mapping")))?;
    let mut all_matched = relative.is_some();
    for (key, expected) in map {
        let matched = match key.as_str() {
            "folder" => matches_folder(expected, folder_components, yaml, rule)?,
            "path" => matches_relative_contains(expected, relative, yaml, rule)?,
            "year" => matches_year(expected, relative, folder_components, effective, yaml, rule)?,
            "tag" | "tags" => {
                matches_tags(expected, effective, yaml, &format!("{rule}.when.{key}"))?
            }
            _ => matches_field_condition(
                key,
                expected,
                effective,
                yaml,
                &format!("{rule}.when.{key}"),
            )?,
        };
        all_matched &= matched;
    }
    Ok(all_matched)
}

fn matches_folder(
    expected: &Value,
    folder_components: &[String],
    yaml: &Path,
    rule: &str,
) -> Result<bool, TrackMetadataError> {
    let patterns = parse_nonempty_string_list(expected, yaml, &format!("{rule}.when.folder"))?;
    let mut matched = false;
    for pat in patterns {
        let is_glob = pat.contains(['*', '?', '[', '{']);
        if is_glob {
            let glob = GlobBuilder::new(&pat.to_ascii_lowercase())
                .literal_separator(false)
                .backslash_escape(false)
                .build()
                .map_err(|e| invalid(yaml, format!("{rule}.when.folder: {e}")))?
                .compile_matcher();
            matched |= folder_components
                .iter()
                .any(|comp| glob.is_match(comp.to_ascii_lowercase()));
        } else {
            let needle = pat.to_ascii_lowercase();
            matched |= folder_components
                .iter()
                .any(|comp| comp.to_ascii_lowercase().contains(&needle));
        }
    }
    Ok(matched)
}

fn matches_relative_contains(
    expected: &Value,
    relative: Option<&Path>,
    yaml: &Path,
    rule: &str,
) -> Result<bool, TrackMetadataError> {
    let patterns = parse_nonempty_string_list(expected, yaml, &format!("{rule}.when.path"))?;
    let rel_str = relative.map(|p| p.to_string_lossy().replace('\\', "/").to_ascii_lowercase());
    let mut matched = false;
    for pat in patterns {
        let is_glob = pat.contains(['*', '?', '[', '{']);
        if is_glob {
            let glob = GlobBuilder::new(&pat.to_ascii_lowercase())
                .literal_separator(false)
                .backslash_escape(false)
                .build()
                .map_err(|e| invalid(yaml, format!("{rule}.when.path: {e}")))?
                .compile_matcher();
            matched |= rel_str.as_deref().is_some_and(|s| glob.is_match(s));
        } else {
            let needle = pat.to_ascii_lowercase();
            matched |= rel_str.as_deref().is_some_and(|s| s.contains(&needle));
        }
    }
    Ok(matched)
}

fn matches_year(
    expected: &Value,
    relative: Option<&Path>,
    folder_components: &[String],
    effective: &MetadataMap,
    yaml: &Path,
    rule: &str,
) -> Result<bool, TrackMetadataError> {
    let years = parse_nonempty_scalar_list(expected, yaml, &format!("{rule}.when.year"))?;
    let event_date = lookup_path(effective, &["archive", "event_date"]).and_then(scalar_to_string);
    let date = lookup_path(effective, &["date"]).and_then(scalar_to_string);
    let year_field = lookup_path(effective, &["year"]).and_then(scalar_to_string);
    let file_name = relative
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .unwrap_or("");

    Ok(years.iter().any(|y| {
        year_field.as_deref().is_some_and(|v| v == y)
            || event_date.as_deref().is_some_and(|v| v.starts_with(y))
            || date.as_deref().is_some_and(|v| v.starts_with(y))
            || folder_components.iter().any(|comp| comp.contains(y))
            || file_name.contains(y)
    }))
}

fn matches_tags(
    expected: &Value,
    effective: &MetadataMap,
    yaml: &Path,
    label: &str,
) -> Result<bool, TrackMetadataError> {
    let required = parse_nonempty_string_list(expected, yaml, label)?;
    let existing = extract_tags(effective);
    Ok(required
        .iter()
        .all(|req| existing.iter().any(|tag| tag.eq_ignore_ascii_case(req))))
}

fn matches_field_condition(
    key: &str,
    expected: &Value,
    effective: &MetadataMap,
    yaml: &Path,
    label: &str,
) -> Result<bool, TrackMetadataError> {
    // Support nested mappings such as `car: { class: LMP2, number: '11' }`
    // as well as dotted paths such as `car.class: LMP2`.
    if let Some(nested) = expected.as_object() {
        if nested.is_empty() {
            return Err(invalid(
                yaml,
                format!("{label} must be a non-empty mapping"),
            ));
        }
        let mut all_ok = true;
        for (sub_key, sub_val) in nested {
            let combined = format!("{key}.{sub_key}");
            all_ok &= matches_field_condition(
                &combined,
                sub_val,
                effective,
                yaml,
                &format!("{label}.{sub_key}"),
            )?;
        }
        return Ok(all_ok);
    }

    let path: Vec<&str> = key.split('.').collect();
    if path.iter().any(|part| part.is_empty()) {
        return Err(invalid(yaml, format!("{label}: empty key segment")));
    }
    let actual = lookup_path(effective, &path);

    if expected.is_null() {
        return Ok(actual.is_none_or(Value::is_null));
    }

    let candidates = parse_nonempty_scalar_list(expected, yaml, label)?;
    let actual_str = actual.and_then(scalar_to_string);
    let mut matched = false;
    for cand in candidates {
        let is_glob = cand.contains(['*', '?', '[', '{']);
        if is_glob {
            let glob = GlobBuilder::new(&cand.to_ascii_lowercase())
                .literal_separator(false)
                .backslash_escape(false)
                .build()
                .map_err(|e| invalid(yaml, format!("{label}: {e}")))?
                .compile_matcher();
            matched |= actual_str
                .as_deref()
                .is_some_and(|s| glob.is_match(s.to_ascii_lowercase()));
        } else {
            matched |= actual_str
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(&cand));
        }
    }
    Ok(matched)
}

fn lookup_path<'a>(map: &'a MetadataMap, path: &[&str]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    let value = map.get(*first)?;
    if rest.is_empty() || value.is_null() {
        Some(value)
    } else {
        lookup_path(value.as_object()?, rest)
    }
}

fn scalar_to_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn parse_nonempty_string_list(
    value: &Value,
    yaml: &Path,
    label: &str,
) -> Result<Vec<String>, TrackMetadataError> {
    let items: Vec<&Value> = match value {
        Value::String(_) => vec![value],
        Value::Array(arr) if !arr.is_empty() => arr.iter().collect(),
        _ => {
            return Err(invalid(
                yaml,
                format!("{label} must be a non-empty string or non-empty list of strings"),
            ))
        }
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let s = item
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid(yaml, format!("{label} must contain non-empty strings")))?;
        out.push(s.to_owned());
    }
    Ok(out)
}

fn parse_nonempty_scalar_list(
    value: &Value,
    yaml: &Path,
    label: &str,
) -> Result<Vec<String>, TrackMetadataError> {
    let items: Vec<&Value> = match value {
        Value::Array(arr) if !arr.is_empty() => arr.iter().collect(),
        Value::String(_) | Value::Number(_) | Value::Bool(_) => vec![value],
        _ => {
            return Err(invalid(
                yaml,
                format!("{label} must be a scalar or non-empty list of scalars"),
            ))
        }
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let s = scalar_to_string(item)
            .ok_or_else(|| invalid(yaml, format!("{label} must contain non-empty scalars")))?;
        out.push(s);
    }
    Ok(out)
}

fn matches_path(
    pattern: &Value,
    relative: Option<&Path>,
    yaml: &Path,
    rule: &str,
) -> Result<bool, TrackMetadataError> {
    let patterns: Vec<&Value> = match pattern {
        Value::String(_) => vec![pattern],
        Value::Array(values) if !values.is_empty() => values.iter().collect(),
        _ => {
            return Err(invalid(
                yaml,
                format!("{rule}.match must be a glob or nonempty list of globs"),
            ))
        }
    };
    let mut matched = false;
    for pattern in patterns {
        let pattern = pattern
            .as_str()
            .ok_or_else(|| invalid(yaml, format!("{rule}.match must contain only strings")))?;
        if pattern.is_empty()
            || pattern.starts_with('/')
            || pattern.contains(['\\', ':'])
            || pattern.split('/').any(|part| matches!(part, "." | ".."))
        {
            return Err(invalid(
                yaml,
                format!("{rule}: glob must be a relative /-separated path: {pattern:?}"),
            ));
        }
        let glob = GlobBuilder::new(pattern)
            .literal_separator(true)
            .backslash_escape(false)
            .build()
            .map_err(|e| invalid(yaml, format!("{rule}: {e}")))?;
        // Validate every pattern, even after one matched.
        let matcher = glob.compile_matcher();
        matched |= relative.is_some_and(|path| matcher.is_match(path));
    }
    Ok(matched)
}

fn validate_license(path: &Path, key: &str, value: &Value) -> Result<(), TrackMetadataError> {
    if value.is_null()
        || value.as_str().is_some_and(|s| {
            s.trim().is_empty() || crate::DRIVER_LICENSE_LEVELS.contains(&s.trim())
        })
    {
        return Ok(());
    }
    Err(invalid(
        path,
        format!(
            "{key} must be one of {} or null",
            crate::DRIVER_LICENSE_LEVELS.join(", ")
        ),
    ))
}

fn validate_metadata(map: &MetadataMap, path: &Path) -> Result<(), TrackMetadataError> {
    let text = |name: &str, value: &Value| {
        if value.is_string() || value.is_number() || value.is_null() {
            Ok(())
        } else {
            Err(invalid(
                path,
                format!("{name} must be text, a number, or null"),
            ))
        }
    };
    for key in ["event", "session", "date", "time"] {
        if let Some(value) = map.get(key) {
            text(key, value)?;
        }
    }
    for key in ["driver", "car", "track"] {
        if let Some(value) = map.get(key) {
            if value.is_null() {
                continue;
            }
            let fields = value
                .as_object()
                .ok_or_else(|| invalid(path, format!("{key} must be a mapping or null")))?;
            if let Some(name) = fields.get("name") {
                text(&format!("{key}.name"), name)?;
            }
        }
    }
    if let Some(driver) = map.get("driver") {
        if let Some(level) = driver.get("license") {
            validate_license(path, "driver.license", level)?;
        }
        if let Some(levels) = driver.get("licenses").filter(|v| !v.is_null()) {
            let levels = levels
                .as_object()
                .ok_or_else(|| invalid(path, "driver.licenses must be a mapping or null"))?;
            for (id, level) in levels {
                if id != "*"
                    && !id
                        .trim()
                        .parse::<f64>()
                        .is_ok_and(|n| n.is_finite() && n > 0.0)
                {
                    return Err(invalid(
                        path,
                        format!("driver.licenses.{id} requires a positive driver ID or '*'"),
                    ));
                }
                validate_license(path, &format!("driver.licenses.{id}"), level)?;
            }
        }
    }
    if let Some(mappings) = map.get("driver").and_then(|d| d.get("mappings")) {
        if !mappings.is_null() {
            let mappings = mappings
                .as_object()
                .ok_or_else(|| invalid(path, "driver.mappings must be a mapping or null"))?;
            for (id, name) in mappings {
                text(&format!("driver.mappings.{id}"), name)?;
            }
        }
    }
    Ok(())
}

/// Validate and resolve a TRACK.yml member, using the archive basename as its virtual path.
pub fn embedded_track_layers(
    bytes: &[u8],
    archive: &Path,
) -> Result<Vec<MetadataMap>, TrackMetadataError> {
    let path = archive.join("TRACK.yml");
    if bytes.len() as u64 > MAX_BYTES {
        return Err(invalid(&path, "TRACK.yml exceeds 1 MiB"));
    }
    document_layers(
        &parse_document(bytes, &path)?,
        archive.file_name().map(Path::new),
        &[],
        &mut MetadataMap::new(),
        &path,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use motorsport_telemetry_core::driver_name_for_id;
    use serde_json::json;

    #[test]
    fn folder_conditions_tags_and_conditional_driver_mappings_apply_to_current_and_subfolders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Root TRACK.yml with chained folder/metadata/year rules and additive tags.
        fs::write(
            root.join("TRACK.yml"),
            r"
car:
  class: LMP2
overrides:
  - when:
      folder: '#11'
    metadata:
      car:
        number: '11'
    add_tags: ['car-11']

  - when:
      folder: '#29'
    metadata:
      car:
        number: '29'
    add_tags: ['car-29']

  - when:
      folder: IMSA
      car.class: LMP2
    metadata:
      series: IMSA WeatherTech SportsCar Championship
    add_tags: ['IMSA', 'LMP2']

  - when:
      car.number: '11'
      car.class: LMP2
      series: '*IMSA*'
      year: 2026
    metadata:
      driver:
        mappings:
          '1': Tobi
        licenses:
          '1': Bronze
    add_tags: ['tobi-car']
",
        )
        .unwrap();

        // Nested subfolder: 2026_IMSA_Daytona/#11_Oreca/CT3/run.pds
        let nested = root.join("2026_IMSA_Daytona/#11_Oreca/CT3");
        fs::create_dir_all(&nested).unwrap();
        let rec_11 = nested.join("run.pds");
        fs::write(&rec_11, b"").unwrap();

        // Directly inside #11 folder (current folder match)
        let direct = root.join("2026_IMSA_#11");
        fs::create_dir_all(&direct).unwrap();
        let rec_direct = direct.join("run.pds");
        fs::write(&rec_direct, b"").unwrap();

        // Different car (#29) in 2026 IMSA: gets IMSA WeatherTech + car 29, NOT Tobi.
        let car29 = root.join("2026_IMSA_Daytona/#29_Oreca/CT3");
        fs::create_dir_all(&car29).unwrap();
        let rec_29 = car29.join("run.pds");
        fs::write(&rec_29, b"").unwrap();

        // Car 11 in 2025 IMSA: gets car 11 + IMSA WeatherTech, NOT Tobi (wrong year).
        let old_year = root.join("2025_IMSA_Daytona/#11_Oreca");
        fs::create_dir_all(&old_year).unwrap();
        let rec_2025 = old_year.join("run.pds");
        fs::write(&rec_2025, b"").unwrap();

        let opts = OpenOptions {
            root_path: Some(root.to_path_buf()),
            ignore_track_yml: false,
        };

        for rec in [&rec_11, &rec_direct] {
            let layers = load_track_metadata(rec, &opts).unwrap();
            let mut resolved = MetadataMap::new();
            layers.apply_to(&mut resolved);
            assert_eq!(resolved["car"]["number"], json!("11"));
            assert_eq!(resolved["car"]["class"], json!("LMP2"));
            assert_eq!(
                resolved["series"],
                json!("IMSA WeatherTech SportsCar Championship")
            );
            assert_eq!(
                resolved["tags"],
                json!(["car-11", "IMSA", "LMP2", "tobi-car"])
            );
            assert_eq!(crate::driver_license_for_id(&resolved, 1.0), "Bronze");
            assert_eq!(driver_name_for_id(&resolved, 1.0), Some("Tobi"));
        }

        let layers_29 = load_track_metadata(&rec_29, &opts).unwrap();
        let mut resolved_29 = MetadataMap::new();
        layers_29.apply_to(&mut resolved_29);
        assert_eq!(resolved_29["car"]["number"], json!("29"));
        assert_eq!(
            resolved_29["series"],
            json!("IMSA WeatherTech SportsCar Championship")
        );
        assert_eq!(resolved_29["tags"], json!(["car-29", "IMSA", "LMP2"]));
        assert_eq!(crate::driver_license_for_id(&resolved_29, 1.0), "Not Rated");
        assert_eq!(driver_name_for_id(&resolved_29, 1.0), None);

        let layers_2025 = load_track_metadata(&rec_2025, &opts).unwrap();
        let mut resolved_2025 = MetadataMap::new();
        layers_2025.apply_to(&mut resolved_2025);
        assert_eq!(resolved_2025["car"]["number"], json!("11"));
        assert_eq!(
            crate::driver_license_for_id(&resolved_2025, 1.0),
            "Not Rated"
        );
        assert_eq!(driver_name_for_id(&resolved_2025, 1.0), None);
    }

    #[test]
    fn nested_when_and_remove_tags_work_across_ancestor_and_child_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("TRACK.yml"),
            r"
overrides:
  - when:
      folder: IMSA
    add_tags: ['IMSA', 'draft']
",
        )
        .unwrap();

        let child = root.join("IMSA_2026/#11");
        fs::create_dir_all(&child).unwrap();
        fs::write(
            child.join("TRACK.yml"),
            r"
car:
  class: LMP2
  number: '11'
overrides:
  - when:
      car:
        class: LMP2
        number: '11'
      tags: ['IMSA']
    remove_tags: ['draft']
    add_tags: ['verified']
",
        )
        .unwrap();
        let rec = child.join("run.pds");
        fs::write(&rec, b"").unwrap();

        let opts = OpenOptions {
            root_path: Some(root.to_path_buf()),
            ignore_track_yml: false,
        };
        let layers = load_track_metadata(&rec, &opts).unwrap();
        let mut resolved = MetadataMap::new();
        layers.apply_to(&mut resolved);
        assert_eq!(resolved["tags"], json!(["IMSA", "verified"]));
    }
}
