//! Signal-based affine alignment and merging of two telemetry recordings.
//!
//! Designed for pairing a high-rate primary logger (such as a Cosworth `MQ12Di`
//! `.pds` lacking GPS and video) with a secondary recording from the same run
//! (such as an `AiM` `SmartyCam` `.MP4` carrying 25 Hz GPS, GPS-locked UTC, and
//! video linkage).
//!
//! Alignment fits an affine clock model directly on the raw opened sources
//! before any MTJ lattice snapping:
//!
//! ```text
//! t_primary = (1 + rate_ppm * 1e-6) * t_secondary + offset_ns
//! ```
//!
//! The primary recording remains authoritative for timeline, laps, identity,
//! and overlapping channels. Secondary channels are affine-warped onto the
//! primary timeline (linear interpolation for continuous channels, circular
//! interpolation for degree headings, nearest-neighbor for discrete channels),
//! video linkage is transferred via an affine [`VideoTimeline`] (`vmap`), and
//! trustworthy GPS-locked `utc` is recovered when the primary lacks one.

use crate::{SignalRoles, SourceExt};
use motorsport_telemetry_core::names;
use motorsport_telemetry_core::placement::{resolve_timezone, resolve_utc_start_ns};
use motorsport_telemetry_core::{
    chunk_bytes, sample_bytes, AbsoluteTimeRange, AppliedPass, Channel, ChannelDisplay,
    ChannelLabel, Chunk, Diagnostic, MetadataMap, SampleTimes, SampleType, SourceIdentity,
    SourceLapMetadata, SourceOrigin, Span, TelemetrySource, VideoFileRef, VideoSyncPoint,
    VideoSyncSegment, VideoTimeline,
};
use motorsport_track_atlas::timezone_for_venue;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use thiserror::Error;

/// Coarse alignment resampling rate (Hz).
const COARSE_HZ: f64 = 10.0;
/// Fine windowed alignment resampling rate (Hz).
const FINE_HZ: f64 = 50.0;
/// Fine window half-width in seconds (total window = 90 s).
const FINE_WINDOW_HALF_S: f64 = 45.0;
/// Spacing between fine window centers in seconds.
const FINE_WINDOW_STEP_S: f64 = 60.0;
/// Fine search half-range around coarse offset in seconds.
const FINE_SEARCH_HALF_S: f64 = 2.5;
/// Maximum allowed clock skew magnitude (ppm) for a valid match.
const MAX_ABS_RATE_PPM: f64 = 300.0;
/// Minimum fraction of active windows that must be inliers for a valid match.
const MIN_INLIER_FRACTION: f64 = 0.60;
/// Maximum allowed RMS windowed residual (ms) for a valid match.
const MAX_RMS_RESIDUAL_MS: f64 = 35.0;
/// Maximum allowed peak windowed residual (ms) for a valid match.
const MAX_PEAK_RESIDUAL_MS: f64 = 60.0;
/// Minimum mean inlier window correlation for a valid match.
const MIN_MEAN_WINDOW_CORR: f64 = 0.75;
/// Inlier residual threshold from robust line (ms).
const INLIER_THRESHOLD_MS: f64 = 50.0;

/// Errors raised while aligning or merging two telemetry sources.
#[derive(Debug, Error)]
pub enum MergeError {
    /// The two recordings do not share enough driving signals to align.
    #[error("no shared driving signals between primary and secondary recordings")]
    NoSharedSignals,
    /// Signal alignment failed validation and rejected the pair as a mismatch.
    #[error("recordings do not match: {reason}")]
    Mismatch {
        /// Human-readable reason for rejection.
        reason: String,
        /// Full diagnostic alignment report.
        report: Box<AlignmentReport>,
    },
}

/// Which secondary channels to append to the merged recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChannelMergePolicy {
    /// Append non-empty secondary channels missing from the primary, skipping
    /// overlapping driving roles and camera/logger power & system diagnostics.
    #[default]
    MissingNonDiagnostic,
    /// Append only GPS-related channels from the secondary recording.
    GpsOnly,
    /// Append every non-empty secondary channel whose normalized name is not
    /// already present with samples in the primary recording.
    AllMissing,
}

/// Options controlling [`align_sources`] and [`merge_sources`].
#[derive(Debug, Clone)]
pub struct MergeOptions {
    /// Which secondary channels to copy into the merged recording.
    pub channel_policy: ChannelMergePolicy,
    /// Minimum overlap duration required for a valid match (seconds).
    pub min_overlap_s: f64,
}

impl Default for MergeOptions {
    fn default() -> Self {
        Self {
            channel_policy: ChannelMergePolicy::MissingNonDiagnostic,
            min_overlap_s: 30.0,
        }
    }
}

/// Diagnostic summary of signal-based affine alignment between two recordings.
#[derive(Debug, Clone)]
pub struct AlignmentReport {
    /// Whether the pair passed all alignment and residual checks.
    pub matched: bool,
    /// Why alignment was rejected when `matched` is `false`.
    pub rejection_reason: Option<String>,
    /// Fitted intercept in nanoseconds (`t_primary = scale * t_secondary + offset_ns`).
    pub offset_ns: i64,
    /// Fitted linear clock skew in parts per million (`scale = 1 + rate_ppm * 1e-6`).
    pub rate_ppm: f64,
    /// Root-mean-square residual across inlier windows in milliseconds.
    pub rms_residual_ms: f64,
    /// Maximum absolute residual across inlier windows in milliseconds.
    pub max_residual_ms: f64,
    /// Mean normalized cross-correlation across inlier windows.
    pub mean_window_corr: f64,
    /// Overlap duration between the aligned recordings in nanoseconds.
    pub overlap_ns: u64,
    /// Number of inlier windows used in the final affine fit.
    pub inlier_windows: usize,
    /// Total active windows evaluated in the overlap.
    pub total_windows: usize,
    /// Normalized driving signal names used for alignment.
    pub signals_used: Vec<String>,
    /// Secondary channel names that will be appended on merge.
    pub planned_channels: Vec<String>,
    /// Whether merging will recover `utc_start_ns` for the primary.
    pub will_recover_utc: bool,
    /// Whether merging will attach video linkage (`vf` / `vmap`).
    pub will_link_video: bool,
}

impl AlignmentReport {
    /// Converts this report into a machine-readable JSON value.
    pub fn to_json(&self) -> Value {
        json!({
            "matched": self.matched,
            "rejection_reason": self.rejection_reason,
            "offset_ns": self.offset_ns,
            "offset_s": self.offset_ns as f64 / 1e9,
            "rate_ppm": self.rate_ppm,
            "rms_residual_ms": self.rms_residual_ms,
            "max_residual_ms": self.max_residual_ms,
            "mean_window_corr": self.mean_window_corr,
            "overlap_ns": self.overlap_ns,
            "overlap_s": self.overlap_ns as f64 / 1e9,
            "inlier_windows": self.inlier_windows,
            "total_windows": self.total_windows,
            "signals_used": self.signals_used,
            "planned_channels": self.planned_channels,
            "will_recover_utc": self.will_recover_utc,
            "will_link_video": self.will_link_video,
        })
    }
}

/// An in-memory channel appended to a [`MergedSource`].
struct WarpedChannel {
    channel: Channel,
    data: Vec<u8>,
    display: ChannelDisplay,
    labels: Vec<ChannelLabel>,
    visible: bool,
}

/// A [`TelemetrySource`] combining a primary recording with affine-warped
/// channels, video linkage, and recovered UTC/timezone from a secondary source.
pub struct MergedSource<P: TelemetrySource> {
    primary: P,
    channels: Vec<Channel>,
    primary_channel_count: usize,
    appended: Vec<WarpedChannel>,
    visible: Vec<bool>,
    utc_start_ns: Option<u64>,
    timezone: String,
    video_files: Vec<VideoFileRef>,
    video_presentation_times_ns: Option<Vec<u64>>,
    video_timeline: Option<VideoTimeline>,
    extra: MetadataMap,
    report: AlignmentReport,
}

impl<P: TelemetrySource> std::fmt::Debug for MergedSource<P> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MergedSource")
            .field("path", &self.primary.path())
            .field("format", &self.primary.format())
            .field("primary_channels", &self.primary_channel_count)
            .field("appended_channels", &self.appended.len())
            .field("utc_start_ns", &self.utc_start_ns)
            .field("timezone", &self.timezone)
            .field("video_files", &self.video_files.len())
            .field("has_video_timeline", &self.video_timeline.is_some())
            .finish_non_exhaustive()
    }
}

impl<P: TelemetrySource> MergedSource<P> {
    /// Returns the alignment report computed when building this merged source.
    pub fn alignment(&self) -> &AlignmentReport {
        &self.report
    }

    /// Names of the secondary channels appended to the primary recording.
    pub fn added_channels(&self) -> Vec<&str> {
        self.appended
            .iter()
            .map(|ch| ch.channel.name.as_str())
            .collect()
    }
}

impl<P: TelemetrySource> TelemetrySource for MergedSource<P> {
    fn path(&self) -> &str {
        self.primary.path()
    }

    fn format(&self) -> &'static str {
        self.primary.format()
    }

    fn channels(&self) -> &[Channel] {
        &self.channels
    }

    fn decode(&self, channel_index: usize, chunk_index: usize, local_index: u64) -> f64 {
        if channel_index < self.primary_channel_count {
            return self.primary.decode(channel_index, chunk_index, local_index);
        }
        let Some(appended) = self
            .appended
            .get(channel_index - self.primary_channel_count)
        else {
            return f64::NAN;
        };
        let Some(chunk) = appended.channel.chunks.get(chunk_index) else {
            return f64::NAN;
        };
        let width = appended.channel.sample_type.byte_width();
        sample_bytes(&appended.data, chunk, local_index, width)
            .and_then(|bytes| appended.channel.sample_type.decode_le(bytes))
            .unwrap_or(f64::NAN)
    }

    fn chunk_bytes(&self, channel_index: usize, chunk_index: usize) -> Option<&[u8]> {
        if channel_index < self.primary_channel_count {
            return self.primary.chunk_bytes(channel_index, chunk_index);
        }
        let appended = self
            .appended
            .get(channel_index - self.primary_channel_count)?;
        let chunk = appended.channel.chunks.get(chunk_index)?;
        chunk_bytes(
            &appended.data,
            chunk,
            appended.channel.sample_type.byte_width(),
        )
    }

    fn sample_affine(&self, channel_index: usize) -> (f64, f64) {
        if channel_index < self.primary_channel_count {
            self.primary.sample_affine(channel_index)
        } else {
            (1.0, 0.0)
        }
    }

    fn absolute_time_range(&self) -> Option<AbsoluteTimeRange> {
        self.primary.absolute_time_range()
    }

    fn sample_times(&self, channel_index: usize) -> SampleTimes<'_> {
        if channel_index < self.primary_channel_count {
            self.primary.sample_times(channel_index)
        } else {
            SampleTimes::Grid
        }
    }

    fn identity(&self) -> SourceIdentity {
        self.primary.identity()
    }

    fn extra_metadata(&self) -> MetadataMap {
        self.extra.clone()
    }

    fn utc_start_ns(&self) -> Option<u64> {
        self.utc_start_ns
    }

    fn timezone(&self) -> String {
        self.timezone.clone()
    }

    fn source_origin(&self) -> Option<SourceOrigin> {
        self.primary.source_origin()
    }

    fn applied_passes(&self) -> &[AppliedPass] {
        self.primary.applied_passes()
    }

    fn channel_visible(&self) -> &[bool] {
        &self.visible
    }

    fn channel_labels(&self, channel_index: usize) -> &[ChannelLabel] {
        if channel_index < self.primary_channel_count {
            self.primary.channel_labels(channel_index)
        } else {
            self.appended
                .get(channel_index - self.primary_channel_count)
                .map_or(&[], |ch| ch.labels.as_slice())
        }
    }

    fn channel_display(&self, channel_index: usize) -> ChannelDisplay {
        if channel_index < self.primary_channel_count {
            self.primary.channel_display(channel_index)
        } else {
            self.appended
                .get(channel_index - self.primary_channel_count)
                .map_or_else(ChannelDisplay::default, |ch| ch.display.clone())
        }
    }

    fn spans(&self) -> &[Span] {
        self.primary.spans()
    }

    fn source_lap_metadata(&self) -> Option<SourceLapMetadata> {
        self.primary.source_lap_metadata()
    }

    fn video_files(&self) -> &[VideoFileRef] {
        &self.video_files
    }

    fn video_frame_count(&self) -> Option<u64> {
        self.video_presentation_times_ns
            .as_ref()
            .filter(|times| !times.is_empty())
            .map(|times| times.len() as u64)
            .or_else(|| self.video_files.first().map(|v| v.frame_count))
            .or_else(|| self.primary.video_frame_count())
    }

    fn video_presentation_times_ns(&self) -> Option<&[u64]> {
        self.video_presentation_times_ns
            .as_deref()
            .or_else(|| self.primary.video_presentation_times_ns())
    }

    fn video_presentation_offset_ns(&self) -> Option<i128> {
        if self.video_timeline.is_some() {
            // `vmap` is the sole authoritative sync clock for merged recordings.
            None
        } else {
            self.primary.video_presentation_offset_ns()
        }
    }

    fn video_timeline(&self) -> Option<&VideoTimeline> {
        self.video_timeline
            .as_ref()
            .or_else(|| self.primary.video_timeline())
    }

    fn video_frame_at(&self, time_ns: u64) -> Option<u64> {
        let pts = self.video_presentation_time_ns(time_ns)?;
        let times = self.video_presentation_times_ns()?;
        if times.is_empty() {
            return None;
        }
        let idx = times.partition_point(|&t| t <= pts);
        Some(idx.saturating_sub(1) as u64)
    }

    fn diagnostics(&self) -> &[Diagnostic] {
        self.primary.diagnostics()
    }
}

fn source_duration_ns(source: &dyn TelemetrySource) -> u64 {
    source
        .channels()
        .iter()
        .map(|ch| ch.duration_ns)
        .max()
        .unwrap_or(0)
}

/// Aligns `secondary` onto `primary`'s timeline using normalized driving
/// signals and returns a detailed [`AlignmentReport`].
///
/// Does not copy samples or modify either source; safe for dry-run inspection.
pub fn align_sources(
    primary: &dyn TelemetrySource,
    secondary: &dyn TelemetrySource,
    options: &MergeOptions,
) -> Result<AlignmentReport, MergeError> {
    let pri_dur = source_duration_ns(primary);
    let sec_dur = source_duration_ns(secondary);
    let shared = collect_shared_signals(primary, secondary);
    if shared.is_empty() {
        return Err(MergeError::NoSharedSignals);
    }

    let signals_used: Vec<String> = shared.iter().map(|s| s.name.to_owned()).collect();
    let planned_indices = select_secondary_channels(primary, secondary, options.channel_policy);
    let planned_channels: Vec<String> = planned_indices
        .iter()
        .map(|&idx| secondary.channels()[idx].name.clone())
        .collect();
    let will_recover_utc = primary_lacks_utc(primary) && secondary_gps_utc(secondary).is_some();
    let will_link_video = !extract_video_files(secondary, false).is_empty();

    let min_overlap_ns = effective_min_overlap_ns(pri_dur, sec_dur, options.min_overlap_s);
    let candidates = coarse_offset_candidates(&shared, pri_dur, sec_dur, min_overlap_ns);

    let mut best: Option<FineFit> = None;
    for coarse_offset_ns in candidates {
        if let Some(fit) = fine_affine_fit(&shared, pri_dur, sec_dur, coarse_offset_ns) {
            let is_better = match &best {
                None => true,
                Some(prev) => {
                    let cur_score = fit.mean_window_corr - (fit.rms_residual_ms / 200.0);
                    let prev_score = prev.mean_window_corr - (prev.rms_residual_ms / 200.0);
                    cur_score > prev_score
                }
            };
            if is_better {
                best = Some(fit);
            }
        }
    }

    let Some(fit) = best else {
        return Ok(AlignmentReport {
            matched: false,
            rejection_reason: Some(
                "no active overlapping windows with correlated driving signals".to_owned(),
            ),
            offset_ns: 0,
            rate_ppm: 0.0,
            rms_residual_ms: f64::INFINITY,
            max_residual_ms: f64::INFINITY,
            mean_window_corr: 0.0,
            overlap_ns: 0,
            inlier_windows: 0,
            total_windows: 0,
            signals_used,
            planned_channels,
            will_recover_utc,
            will_link_video,
        });
    };

    let overlap_ns = compute_overlap_ns(pri_dur, sec_dur, fit.offset_ns, fit.rate_ppm);
    let min_inliers = if overlap_ns >= 180_000_000_000 { 3 } else { 1 };

    let mut reasons = Vec::new();
    if overlap_ns < min_overlap_ns {
        reasons.push(format!(
            "overlap {:.1}s is below minimum {:.1}s",
            overlap_ns as f64 / 1e9,
            min_overlap_ns as f64 / 1e9
        ));
    }
    if fit.inlier_windows < min_inliers {
        reasons.push(format!(
            "only {} inlier window(s) (need at least {min_inliers})",
            fit.inlier_windows
        ));
    }
    let inlier_fraction = if fit.total_windows > 0 {
        fit.inlier_windows as f64 / fit.total_windows as f64
    } else {
        0.0
    };
    if fit.total_windows >= 3 && inlier_fraction < MIN_INLIER_FRACTION {
        reasons.push(format!(
            "only {}/{} ({:.0}%) active windows agree (need at least {:.0}%)",
            fit.inlier_windows,
            fit.total_windows,
            inlier_fraction * 100.0,
            MIN_INLIER_FRACTION * 100.0,
        ));
    }
    if fit.mean_window_corr < MIN_MEAN_WINDOW_CORR {
        reasons.push(format!(
            "mean window correlation {:.3} is below {MIN_MEAN_WINDOW_CORR:.2}",
            fit.mean_window_corr
        ));
    }
    if fit.rate_ppm.abs() > MAX_ABS_RATE_PPM {
        reasons.push(format!(
            "fitted clock skew {:.1} ppm exceeds ±{MAX_ABS_RATE_PPM:.0} ppm",
            fit.rate_ppm
        ));
    }
    if fit.rms_residual_ms > MAX_RMS_RESIDUAL_MS {
        reasons.push(format!(
            "RMS residual {:.1} ms exceeds {MAX_RMS_RESIDUAL_MS:.0} ms",
            fit.rms_residual_ms
        ));
    }
    if fit.max_residual_ms > MAX_PEAK_RESIDUAL_MS {
        reasons.push(format!(
            "max residual {:.1} ms exceeds {MAX_PEAK_RESIDUAL_MS:.0} ms",
            fit.max_residual_ms
        ));
    }

    let matched = reasons.is_empty();
    let rejection_reason = (!matched).then(|| reasons.join("; "));

    Ok(AlignmentReport {
        matched,
        rejection_reason,
        offset_ns: fit.offset_ns,
        rate_ppm: fit.rate_ppm,
        rms_residual_ms: fit.rms_residual_ms,
        max_residual_ms: fit.max_residual_ms,
        mean_window_corr: fit.mean_window_corr,
        overlap_ns,
        inlier_windows: fit.inlier_windows,
        total_windows: fit.total_windows,
        signals_used,
        planned_channels,
        will_recover_utc,
        will_link_video,
    })
}

/// Aligns `secondary` onto `primary` and builds a [`MergedSource`] carrying
/// primary's channels, affine-warped secondary channels, synced video linkage
/// (`vf` + `vmap`), recovered UTC/timezone, and merge provenance in `meta`.
///
/// Returns [`MergeError::Mismatch`] if alignment validation rejects the pair.
pub fn merge_sources<P: TelemetrySource>(
    primary: P,
    secondary: &dyn TelemetrySource,
    options: &MergeOptions,
) -> Result<MergedSource<P>, MergeError> {
    let report = align_sources(&primary, secondary, options)?;
    if !report.matched {
        let reason = report
            .rejection_reason
            .clone()
            .unwrap_or_else(|| "alignment rejected".to_owned());
        return Err(MergeError::Mismatch {
            reason,
            report: Box::new(report),
        });
    }

    let pri_dur = source_duration_ns(&primary);
    let primary_channels = primary.channels().to_vec();
    let primary_channel_count = primary_channels.len();
    let mut next_id = primary_channels
        .iter()
        .map(|c| c.id)
        .max()
        .map_or(0, |m| m.saturating_add(1));

    let selected = select_secondary_channels(&primary, secondary, options.channel_policy);
    let mut appended = Vec::with_capacity(selected.len());
    let mut channels = primary_channels;
    let mut visible: Vec<bool> = {
        let pri_vis = primary.channel_visible();
        (0..primary_channel_count)
            .map(|i| pri_vis.get(i).copied().unwrap_or(true))
            .collect()
    };

    for sec_idx in selected {
        if let Some(warped) = warp_secondary_channel(
            secondary,
            sec_idx,
            next_id,
            pri_dur,
            report.offset_ns,
            report.rate_ppm,
        ) {
            next_id = next_id.saturating_add(1);
            channels.push(warped.channel.clone());
            visible.push(warped.visible);
            appended.push(warped);
        }
    }

    // Video linkage transfer: clear stale per-file `po` and emit affine `vmap`.
    let (video_files, video_presentation_times_ns, video_timeline) = build_merged_video_linkage(
        &primary,
        secondary,
        pri_dur,
        report.offset_ns,
        report.rate_ppm,
    );

    // Recover trustworthy UTC if primary lacks one and secondary is GPS-locked.
    let mut timezone = resolve_timezone(&primary);
    let primary_utc = resolve_utc_start_ns(&primary, &timezone);
    let (utc_start_ns, utc_recovered) = if primary_utc.is_some() {
        (primary_utc, false)
    } else if let Some(sec_utc) = secondary_gps_utc(secondary) {
        let recovered = i128::from(sec_utc) - i128::from(report.offset_ns);
        match u64::try_from(recovered) {
            Ok(utc) => (Some(utc), true),
            Err(_) => (None, false),
        }
    } else {
        (None, false)
    };

    // Build preliminary MergedSource to match track & resolve timezone if needed.
    let mut extra = primary.extra_metadata();
    let added_names: Vec<String> = appended.iter().map(|c| c.channel.name.clone()).collect();
    let video_linked = video_timeline.is_some();
    extra.insert(
        "merge".to_owned(),
        json!({
            "secondary_path": secondary.path(),
            "secondary_format": secondary.format(),
            "offset_ns": report.offset_ns,
            "rate_ppm": (report.rate_ppm * 1000.0).round() / 1000.0,
            "rms_residual_ms": (report.rms_residual_ms * 100.0).round() / 100.0,
            "max_residual_ms": (report.max_residual_ms * 100.0).round() / 100.0,
            "mean_window_corr": (report.mean_window_corr * 10000.0).round() / 10000.0,
            "overlap_ns": report.overlap_ns,
            "added_channels": added_names,
            "utc_recovered": utc_recovered,
            "video_linked": video_linked,
        }),
    );

    let mut merged = MergedSource {
        primary,
        channels,
        primary_channel_count,
        appended,
        visible,
        utc_start_ns,
        timezone: String::new(),
        video_files,
        video_presentation_times_ns,
        video_timeline,
        extra,
        report,
    };

    if timezone.is_empty() {
        if let Some(track) = merged.match_track() {
            if let Some(tz) = timezone_for_venue(track.matched.track.name) {
                tz.clone_into(&mut timezone);
            }
        }
        if timezone.is_empty() {
            timezone = resolve_timezone(secondary);
        }
    }
    merged.timezone = timezone;

    Ok(merged)
}

// ---------------------------------------------------------------------------
// Signal extraction & FFT / windowed affine alignment
// ---------------------------------------------------------------------------

struct SharedSignal<'a> {
    name: &'static str,
    primary: &'a dyn TelemetrySource,
    pri_idx: usize,
    secondary: &'a dyn TelemetrySource,
    sec_idx: usize,
}

impl SharedSignal<'_> {
    fn sample_primary(&self, time_ns: u64) -> Option<f64> {
        let raw = self.primary.sample_at(self.pri_idx, time_ns, true)?;
        raw.is_finite().then_some(raw)
    }

    fn sample_secondary(&self, time_ns: u64) -> Option<f64> {
        let raw = self.secondary.sample_at(self.sec_idx, time_ns, true)?;
        raw.is_finite().then_some(raw)
    }
}

fn collect_shared_signals<'a>(
    primary: &'a dyn TelemetrySource,
    secondary: &'a dyn TelemetrySource,
) -> Vec<SharedSignal<'a>> {
    let pri_roles = primary.signal_roles();
    let sec_roles = secondary.signal_roles();

    let candidates: [(&'static str, Option<usize>, Option<usize>); 7] = [
        ("throttle", pri_roles.throttle, sec_roles.throttle),
        ("speed", pri_roles.speed, sec_roles.speed),
        (
            "brake_pressure",
            pri_roles.brake_pressure,
            sec_roles.brake_pressure,
        ),
        ("brake", pri_roles.brake, sec_roles.brake),
        ("steering", pri_roles.steering, sec_roles.steering),
        ("rpm", pri_roles.rpm, sec_roles.rpm),
        ("gear", pri_roles.gear, sec_roles.gear),
    ];

    let mut out = Vec::new();
    for (name, p_idx, s_idx) in candidates {
        if let (Some(pri_idx), Some(sec_idx)) = (p_idx, s_idx) {
            if primary.channels()[pri_idx].sample_count > 0
                && secondary.channels()[sec_idx].sample_count > 0
            {
                out.push(SharedSignal {
                    name,
                    primary,
                    pri_idx,
                    secondary,
                    sec_idx,
                });
            }
        }
    }
    out
}

fn resample_zscore(
    sample: impl Fn(u64) -> Option<f64>,
    start_ns: u64,
    count: usize,
    step_ns: u64,
) -> Option<(Vec<f64>, usize)> {
    let mut raw = Vec::with_capacity(count);
    let mut sum = 0.0;
    let mut valid = 0usize;
    for i in 0..count {
        let t = start_ns.saturating_add((i as u64).saturating_mul(step_ns));
        if let Some(v) = sample(t) {
            raw.push(Some(v));
            sum += v;
            valid += 1;
        } else {
            raw.push(None);
        }
    }
    if valid < 16 {
        return None;
    }
    let mean = sum / valid as f64;
    let mut var = 0.0;
    for v in raw.iter().flatten() {
        let d = *v - mean;
        var += d * d;
    }
    let std = (var / valid as f64).sqrt();
    if !std.is_finite() || std < 1e-6 {
        return None;
    }
    let inv_std = 1.0 / std;
    let normalized: Vec<f64> = raw
        .into_iter()
        .map(|opt| opt.map_or(0.0, |v| (v - mean) * inv_std))
        .collect();
    Some((normalized, valid))
}

fn effective_min_overlap_ns(pri_dur: u64, sec_dur: u64, min_overlap_s: f64) -> u64 {
    let shorter = pri_dur.min(sec_dur);
    let configured = (min_overlap_s.max(5.0) * 1e9) as u64;
    configured.min(shorter / 2).max(1)
}

/// Uses radix-2 FFT cross-correlation across all shared signals at 10 Hz to
/// return up to 3 distinct coarse offset candidates (separated by >= 15 s).
fn coarse_offset_candidates(
    shared: &[SharedSignal<'_>],
    pri_dur: u64,
    sec_dur: u64,
    min_overlap_ns: u64,
) -> Vec<i64> {
    let step_ns = (1e9 / COARSE_HZ).round() as u64;
    let n_pri = (pri_dur / step_ns) as usize + 1;
    let n_sec = (sec_dur / step_ns) as usize + 1;
    let min_overlap_bins = ((min_overlap_ns / step_ns) as usize).max(10);
    if n_pri < min_overlap_bins || n_sec < min_overlap_bins {
        return Vec::new();
    }

    let fft_len = (n_pri + n_sec).next_power_of_two();
    let lag_min = -((n_sec - min_overlap_bins) as isize);
    let lag_max = (n_pri - min_overlap_bins) as isize;
    let num_lags = (lag_max - lag_min + 1) as usize;
    let mut score_sum = vec![0.0f64; num_lags];
    let mut weight_sum = vec![0.0f64; num_lags];

    for sig in shared {
        let Some((p_vec, _)) = resample_zscore(|t| sig.sample_primary(t), 0, n_pri, step_ns) else {
            continue;
        };
        let Some((s_vec, _)) = resample_zscore(|t| sig.sample_secondary(t), 0, n_sec, step_ns)
        else {
            continue;
        };

        // Cross-correlation: C[lag] = sum_k p[k + lag] * s[k]
        // In FFT: IFFT(FFT(p) * conj(FFT(s)))
        let mut p_re = vec![0.0; fft_len];
        let mut p_im = vec![0.0; fft_len];
        let mut s_re = vec![0.0; fft_len];
        let mut s_im = vec![0.0; fft_len];
        p_re[..n_pri].copy_from_slice(&p_vec);
        s_re[..n_sec].copy_from_slice(&s_vec);

        fft_in_place(&mut p_re, &mut p_im, false);
        fft_in_place(&mut s_re, &mut s_im, false);

        for i in 0..fft_len {
            let pr = p_re[i];
            let pi = p_im[i];
            let sr = s_re[i];
            let si = s_im[i];
            // p * conj(s)
            p_re[i] = pr * sr + pi * si;
            p_im[i] = pi * sr - pr * si;
        }
        fft_in_place(&mut p_re, &mut p_im, true);

        // Normalize by `overlap.max(shorter / 3)` so short boundary pit-box
        // overlaps (where globally z-scored signals sit at extreme values)
        // cannot outscore the true full-run alignment.
        let min_norm = (n_pri.min(n_sec) / 3).max(min_overlap_bins);
        for (idx, lag) in (lag_min..=lag_max).enumerate() {
            let fft_idx = if lag >= 0 {
                lag as usize
            } else {
                (fft_len as isize + lag) as usize
            };
            let ov_start = (-lag).max(0) as usize;
            let ov_end = (n_pri as isize - lag).min(n_sec as isize) as usize;
            let overlap = ov_end.saturating_sub(ov_start);
            if overlap >= min_overlap_bins {
                score_sum[idx] += p_re[fft_idx] / overlap.max(min_norm) as f64;
                weight_sum[idx] += 1.0;
            }
        }
    }

    let mut ranked: Vec<(usize, f64)> = score_sum
        .iter()
        .zip(&weight_sum)
        .enumerate()
        .filter(|(_, (_, &w))| w > 0.0)
        .map(|(idx, (&s, &w))| (idx, s / w))
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));

    let min_sep_bins = (15.0 * COARSE_HZ) as usize;
    let mut chosen: Vec<usize> = Vec::new();
    for (idx, _) in ranked {
        if chosen.iter().all(|&c| c.abs_diff(idx) >= min_sep_bins) {
            chosen.push(idx);
            if chosen.len() == 3 {
                break;
            }
        }
    }

    chosen
        .into_iter()
        .map(|idx| (lag_min + idx as isize) as i64 * step_ns as i64)
        .collect()
}

struct FineFit {
    offset_ns: i64,
    rate_ppm: f64,
    rms_residual_ms: f64,
    max_residual_ms: f64,
    mean_window_corr: f64,
    inlier_windows: usize,
    total_windows: usize,
}

fn fine_affine_fit(
    shared: &[SharedSignal<'_>],
    pri_dur: u64,
    sec_dur: u64,
    coarse_offset_ns: i64,
) -> Option<FineFit> {
    let step_ns = (1e9 / FINE_HZ).round() as u64;
    let ov_sec_start = (-coarse_offset_ns).max(0) as u64;
    let ov_sec_end = (pri_dur as i64 - coarse_offset_ns).min(sec_dur as i64);
    if ov_sec_end <= ov_sec_start as i64 {
        return None;
    }
    let ov_sec_end = ov_sec_end as u64;
    let search_bins = (FINE_SEARCH_HALF_S * FINE_HZ).round() as isize;
    let search_ns = (search_bins as u64) * step_ns;

    // Inset overlap by `search_ns` on both ends so every window has full search headroom.
    let usable_start = ov_sec_start.saturating_add(search_ns);
    let usable_end = ov_sec_end.saturating_sub(search_ns);
    if usable_end <= usable_start {
        return None;
    }
    let ov_dur = usable_end - usable_start;

    let half_w_ns = ((FINE_WINDOW_HALF_S * 1e9) as u64).min(ov_dur / 2);
    let step_w_ns = ((FINE_WINDOW_STEP_S * 1e9) as u64).max(10_000_000_000);

    let mut centers = Vec::new();
    if ov_dur <= 2 * half_w_ns + 1_000_000_000 {
        centers.push(usable_start + ov_dur / 2);
    } else {
        let mut c = usable_start + half_w_ns;
        while c + half_w_ns <= usable_end {
            centers.push(c);
            c = c.saturating_add(step_w_ns);
        }
        // Always include the tail window if not already covered closely.
        let tail_center = usable_end - half_w_ns;
        if centers
            .last()
            .is_some_and(|&last| tail_center.saturating_sub(last) > step_w_ns / 2)
        {
            centers.push(tail_center);
        }
    }

    let win_bins = ((2 * half_w_ns) / step_ns) as usize;
    if win_bins < 50 {
        return None;
    }

    // Measure (t_sec_s, local_offset_ns, window_corr) per active window.
    let mut measurements: Vec<(f64, f64, f64)> = Vec::new();
    for center_sec in centers {
        let s_start = center_sec.saturating_sub(half_w_ns);
        let p_center = center_sec as i64 + coarse_offset_ns;
        let p_start = p_center - half_w_ns as i64 - search_ns as i64;
        if p_start < 0 || (p_start as u64) + 2 * half_w_ns + 2 * search_ns > pri_dur {
            continue;
        }
        let p_start = p_start as u64;
        let p_bins = win_bins + (2 * search_bins as usize);

        let num_lags = (2 * search_bins + 1) as usize;
        let mut corr_sum = vec![0.0f64; num_lags];
        let mut active_sigs = 0usize;

        for sig in shared {
            let Some((s_norm, _)) =
                resample_zscore(|t| sig.sample_secondary(t), s_start, win_bins, step_ns)
            else {
                continue;
            };
            let Some((p_norm, _)) =
                resample_zscore(|t| sig.sample_primary(t), p_start, p_bins, step_ns)
            else {
                continue;
            };
            let inv_n = 1.0 / win_bins as f64;
            for (lag_idx, slot) in corr_sum.iter_mut().enumerate() {
                let mut dot = 0.0;
                let p_slice = &p_norm[lag_idx..lag_idx + win_bins];
                for (a, b) in s_norm.iter().zip(p_slice) {
                    dot += a * b;
                }
                *slot += dot * inv_n;
            }
            active_sigs += 1;
        }

        if active_sigs == 0 {
            continue;
        }
        let inv_sigs = 1.0 / active_sigs as f64;
        for v in &mut corr_sum {
            *v *= inv_sigs;
        }

        let (best_idx, &best_corr) = corr_sum
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))?;

        // Parabolic sub-bin refinement around peak.
        let sub_bin = if best_idx > 0 && best_idx + 1 < corr_sum.len() {
            let y0 = corr_sum[best_idx - 1];
            let y1 = corr_sum[best_idx];
            let y2 = corr_sum[best_idx + 1];
            let denom = 2.0 * (y0 - 2.0 * y1 + y2);
            if denom.abs() > 1e-12 {
                ((y0 - y2) / denom).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        } else {
            0.0
        };

        let delta_bins = (best_idx as isize - search_bins) as f64 + sub_bin;
        let local_offset_ns = coarse_offset_ns as f64 + delta_bins * step_ns as f64;
        measurements.push((center_sec as f64 / 1e9, local_offset_ns, best_corr));
    }

    let total_windows = measurements.len();
    if total_windows == 0 {
        return None;
    }

    // Robust initial line via Theil-Sen median slope + median intercept.
    let (robust_slope_ns_per_s, robust_intercept_ns) = if total_windows == 1 {
        (0.0, measurements[0].1)
    } else {
        let mut slopes = Vec::new();
        for i in 0..total_windows {
            for j in (i + 1)..total_windows {
                let dt = measurements[j].0 - measurements[i].0;
                if dt.abs() > 1.0 {
                    slopes.push((measurements[j].1 - measurements[i].1) / dt);
                }
            }
        }
        let slope = median(&mut slopes).unwrap_or(0.0);
        let mut intercepts: Vec<f64> = measurements
            .iter()
            .map(|&(t, off, _)| off - slope * t)
            .collect();
        let intercept = median(&mut intercepts).unwrap_or(measurements[0].1);
        (slope, intercept)
    };

    // Filter inliers within INLIER_THRESHOLD_MS and corr >= 0.55.
    let inlier_thresh_ns = INLIER_THRESHOLD_MS * 1e6;
    let inliers: Vec<(f64, f64, f64)> = measurements
        .iter()
        .copied()
        .filter(|&(t, off, corr)| {
            let pred = robust_intercept_ns + robust_slope_ns_per_s * t;
            (off - pred).abs() <= inlier_thresh_ns && corr >= 0.55
        })
        .collect();

    let used = if inliers.is_empty() {
        &measurements
    } else {
        &inliers
    };

    // Final OLS fit on inliers.
    let (slope_ns_per_s, intercept_ns) = ols_fit(used);
    let mut sq_err = 0.0;
    let mut max_err_ns = 0.0f64;
    let mut corr_acc = 0.0;
    for &(t, off, corr) in used {
        let err = (off - (intercept_ns + slope_ns_per_s * t)).abs();
        sq_err += err * err;
        max_err_ns = max_err_ns.max(err);
        corr_acc += corr;
    }
    let rms_ns = (sq_err / used.len() as f64).sqrt();

    Some(FineFit {
        offset_ns: intercept_ns.round() as i64,
        // slope is ns per second == parts per billion; divide by 1000 for ppm.
        rate_ppm: slope_ns_per_s / 1000.0,
        rms_residual_ms: rms_ns / 1e6,
        max_residual_ms: max_err_ns / 1e6,
        mean_window_corr: corr_acc / used.len() as f64,
        inlier_windows: inliers.len(),
        total_windows,
    })
}

fn ols_fit(points: &[(f64, f64, f64)]) -> (f64, f64) {
    if points.len() <= 1 {
        return (0.0, points.first().map_or(0.0, |p| p.1));
    }
    let n = points.len() as f64;
    let mean_t = points.iter().map(|p| p.0).sum::<f64>() / n;
    let mean_y = points.iter().map(|p| p.1).sum::<f64>() / n;
    let mut cov = 0.0;
    let mut var = 0.0;
    for &(t, y, _) in points {
        let dt = t - mean_t;
        cov += dt * (y - mean_y);
        var += dt * dt;
    }
    if var < 1e-9 {
        return (0.0, mean_y);
    }
    let slope = cov / var;
    let intercept = mean_y - slope * mean_t;
    (slope, intercept)
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[mid])
    } else {
        Some(f64::midpoint(values[mid - 1], values[mid]))
    }
}

fn compute_overlap_ns(pri_dur: u64, sec_dur: u64, offset_ns: i64, rate_ppm: f64) -> u64 {
    let scale = 1.0 + rate_ppm * 1e-6;
    let sec_start_in_pri = offset_ns as f64;
    let sec_end_in_pri = scale * sec_dur as f64 + offset_ns as f64;
    let start = sec_start_in_pri.max(0.0);
    let end = sec_end_in_pri.min(pri_dur as f64);
    if end > start {
        (end - start).round() as u64
    } else {
        0
    }
}

/// Iterative radix-2 Cooley-Tukey FFT (`re.len()` must be a power of 2).
fn fft_in_place(re: &mut [f64], im: &mut [f64], inverse: bool) {
    let n = re.len();
    debug_assert!(n.is_power_of_two() && im.len() == n);

    // Bit-reversal permutation.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let sign = if inverse { 1.0 } else { -1.0 };
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let angle = sign * std::f64::consts::TAU / len as f64;
        let wlen_re = angle.cos();
        let wlen_im = angle.sin();
        let mut i = 0usize;
        while i < n {
            let mut w_re = 1.0;
            let mut w_im = 0.0;
            for k in 0..half {
                let u_re = re[i + k];
                let u_im = im[i + k];
                let vr = re[i + k + half];
                let vi = im[i + k + half];
                let t_re = vr * w_re - vi * w_im;
                let t_im = vr * w_im + vi * w_re;
                re[i + k] = u_re + t_re;
                im[i + k] = u_im + t_im;
                re[i + k + half] = u_re - t_re;
                im[i + k + half] = u_im - t_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
            }
            i += len;
        }
        len <<= 1;
    }

    if inverse {
        let inv_n = 1.0 / n as f64;
        for (r, i) in re.iter_mut().zip(im.iter_mut()) {
            *r *= inv_n;
            *i *= inv_n;
        }
    }
}

// ---------------------------------------------------------------------------
// Channel selection & affine warping
// ---------------------------------------------------------------------------

fn select_secondary_channels(
    primary: &dyn TelemetrySource,
    secondary: &dyn TelemetrySource,
    policy: ChannelMergePolicy,
) -> Vec<usize> {
    let pri_non_empty: BTreeSet<String> = primary
        .channels()
        .iter()
        .filter(|ch| ch.sample_count > 0)
        .map(|ch| names::normalize(&ch.name))
        .collect();

    let pri_roles = primary.signal_roles();
    let sec_roles = secondary.signal_roles();
    let overlapping_sec_role_indices = overlapping_driving_role_indices(&pri_roles, &sec_roles);

    let mut chosen = Vec::new();
    for (idx, ch) in secondary.channels().iter().enumerate() {
        if ch.sample_count == 0 {
            continue;
        }
        let norm = names::normalize(&ch.name);
        if pri_non_empty.contains(&norm) {
            continue;
        }
        let keep = match policy {
            ChannelMergePolicy::GpsOnly => is_gps_channel(&ch.name),
            ChannelMergePolicy::AllMissing => true,
            ChannelMergePolicy::MissingNonDiagnostic => {
                !overlapping_sec_role_indices.contains(&idx) && !is_diagnostic_channel(&ch.name)
            }
        };
        if keep {
            chosen.push(idx);
        }
    }
    chosen
}

fn overlapping_driving_role_indices(pri: &SignalRoles, sec: &SignalRoles) -> BTreeSet<usize> {
    let mut skip = BTreeSet::new();
    let pairs = [
        (pri.speed, sec.speed),
        (pri.throttle, sec.throttle),
        (pri.brake, sec.brake),
        (pri.brake_pressure, sec.brake_pressure),
        (pri.clutch, sec.clutch),
        (pri.steering, sec.steering),
        (pri.gear, sec.gear),
        (pri.rpm, sec.rpm),
        (pri.lap_number, sec.lap_number),
        (pri.lap_time, sec.lap_time),
        (pri.lap_distance, sec.lap_distance),
    ];
    for (p, s) in pairs {
        if p.is_some() {
            if let Some(sec_idx) = s {
                skip.insert(sec_idx);
            }
        }
    }
    skip
}

fn is_gps_channel(name: &str) -> bool {
    let norm = names::normalize(name);
    norm.starts_with("gps")
        || matches!(
            norm.as_str(),
            "latitude"
                | "longitude"
                | "altitude"
                | "satellites"
                | "sats"
                | "fixtype"
                | "hdop"
                | "pdop"
                | "vdop"
                | "heading"
        )
}

fn is_diagnostic_channel(name: &str) -> bool {
    let norm = names::normalize(name);
    norm.starts_with("chg")
        || norm.starts_with("charger")
        || norm.starts_with("dirty")
        || norm.starts_with("writeback")
        || norm.starts_with("loggertemp")
        || norm.starts_with("swstatus")
        || norm.starts_with("hwstatus")
        || norm.starts_with("vbout")
        || norm.starts_with("extbatt")
        || norm.starts_with("intbatt")
        || norm.starts_with("battery")
        || norm.starts_with("inttemp")
        || norm.starts_with("cputemp")
        || norm.starts_with("sdcard")
        || norm.starts_with("freespace")
        || norm.starts_with("canerr")
        || norm == "masterclock"
        || norm == "inputvoltage"
}

fn is_discrete_channel(channel: &Channel) -> bool {
    let norm = names::normalize(&channel.name);
    norm.contains("fixtype")
        || norm.contains("flags")
        || norm.contains("satellites")
        || norm.contains("sats")
        || norm.contains("gpsweek")
        || norm == "week"
        || norm == "gear"
        || norm.contains("gearpos")
        || norm.contains("status")
        || norm.contains("state")
        || norm.contains("mode")
}

fn is_circular_heading_channel(channel: &Channel) -> bool {
    let norm = names::normalize(&channel.name);
    (norm.contains("heading") || norm.contains("course") || norm.contains("bearing"))
        && (channel.unit.eq_ignore_ascii_case("deg") || channel.unit == "°")
}

fn warp_secondary_channel(
    secondary: &dyn TelemetrySource,
    sec_idx: usize,
    new_id: u32,
    pri_dur: u64,
    offset_ns: i64,
    rate_ppm: f64,
) -> Option<WarpedChannel> {
    let sec_ch = secondary.channels().get(sec_idx)?;
    let period_ns = sec_ch
        .chunks
        .first()
        .map(|c| c.sample_period_ns)
        .filter(|&p| p > 0)
        .unwrap_or(40_000_000);

    let scale = 1.0 + rate_ppm * 1e-6;
    let inv_scale = 1.0 / scale;

    // Determine secondary's active time span and map into primary [0, pri_dur].
    let sec_first_ns = sec_ch.chunks.first().map_or(0, |c| c.time_base_ns);
    let sec_last_ns = sec_ch.duration_ns.max(sec_first_ns);
    let host_start_f = (scale * sec_first_ns as f64 + offset_ns as f64).max(0.0);
    let host_end_f = (scale * sec_last_ns as f64 + offset_ns as f64).min(pri_dur as f64);
    if host_end_f < host_start_f {
        return None;
    }

    let t0_ns = (host_start_f / period_ns as f64).ceil() as u64 * period_ns;
    if t0_ns > pri_dur {
        return None;
    }
    let host_end_ns = host_end_f.floor() as u64;
    if host_end_ns < t0_ns {
        return None;
    }
    let sample_count = (host_end_ns - t0_ns) / period_ns + 1;
    if sample_count == 0 {
        return None;
    }

    let discrete = is_discrete_channel(sec_ch);
    let circular = !discrete && is_circular_heading_channel(sec_ch);
    let mut data = Vec::with_capacity((sample_count as usize) * SampleType::F64.byte_width());
    let mut encoded = [0u8; 8];

    for k in 0..sample_count {
        let t_host = t0_ns.saturating_add(k.saturating_mul(period_ns));
        let t_sec_f = (t_host as f64 - offset_ns as f64) * inv_scale;
        let value = if t_sec_f < 0.0 || t_sec_f > sec_last_ns as f64 {
            f64::NAN
        } else {
            let t_sec = t_sec_f.round() as u64;
            if discrete {
                secondary
                    .sample_at(sec_idx, t_sec, false)
                    .unwrap_or(f64::NAN)
            } else if circular {
                sample_circular_deg(secondary, sec_idx, t_sec, period_ns)
            } else {
                secondary
                    .sample_at(sec_idx, t_sec, true)
                    .unwrap_or(f64::NAN)
            }
        };
        let n = SampleType::F64.encode_le(value, &mut encoded);
        data.extend_from_slice(&encoded[..n]);
    }

    let duration_ns = t0_ns.saturating_add(sample_count.saturating_mul(period_ns));
    let channel = Channel {
        id: new_id,
        name: sec_ch.name.clone(),
        unit: sec_ch.unit.clone(),
        unit_source: sec_ch.unit_source,
        sample_type: SampleType::F64,
        chunks: vec![Chunk {
            sample_period_ns: period_ns,
            sample_count,
            data_ptr: 0,
            sample_base: 0,
            time_base_ns: t0_ns,
        }],
        sample_count,
        duration_ns,
    };

    let visible = secondary
        .channel_visible()
        .get(sec_idx)
        .copied()
        .unwrap_or(true);

    Some(WarpedChannel {
        channel,
        data,
        display: secondary.channel_display(sec_idx),
        labels: Vec::new(),
        visible,
    })
}

fn sample_circular_deg(
    source: &dyn TelemetrySource,
    channel_index: usize,
    time_ns: u64,
    period_ns: u64,
) -> f64 {
    let half = period_ns / 2;
    let a = source.sample_at(channel_index, time_ns.saturating_sub(half), false);
    let b = source.sample_at(channel_index, time_ns.saturating_add(half), false);
    match (a, b) {
        (Some(v0), Some(v1)) if v0.is_finite() && v1.is_finite() => {
            if (v1 - v0).abs() > 180.0 {
                // Near 0°/360° wrap: nearest sample avoids interpolating through 180°.
                source
                    .sample_at(channel_index, time_ns, false)
                    .unwrap_or(f64::NAN)
            } else {
                source
                    .sample_at(channel_index, time_ns, true)
                    .unwrap_or(f64::NAN)
            }
        }
        _ => source
            .sample_at(channel_index, time_ns, false)
            .unwrap_or(f64::NAN),
    }
}

// ---------------------------------------------------------------------------
// Video linkage & UTC helpers
// ---------------------------------------------------------------------------

fn hash_video_file(path: &Path) -> Option<[u8; 32]> {
    let mut file = File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(*hasher.finalize().as_bytes())
}

fn extract_video_files(secondary: &dyn TelemetrySource, compute_hash: bool) -> Vec<VideoFileRef> {
    let sec_path = Path::new(secondary.path());
    let mut videos = secondary.video_files().to_vec();
    if videos.is_empty() {
        if let Some(count) = secondary.video_frame_count() {
            if let Some(name) = sec_path.file_name() {
                videos.push(VideoFileRef {
                    filename: name.to_string_lossy().into_owned(),
                    index: 1,
                    blake3: None,
                    frame_count: count,
                    presentation_offset_ns: None,
                });
            }
        }
    }
    // Always clear stale per-file `po` so `vmap` is authoritative.
    for v in &mut videos {
        v.presentation_offset_ns = None;
        if compute_hash && v.blake3.is_none() {
            let candidate = if sec_path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == v.filename)
            {
                sec_path.to_path_buf()
            } else if let Some(parent) = sec_path.parent() {
                parent.join(&v.filename)
            } else {
                Path::new(&v.filename).to_path_buf()
            };
            if candidate.is_file() {
                v.blake3 = hash_video_file(&candidate);
            }
        }
    }
    videos
}

fn build_merged_video_linkage(
    primary: &dyn TelemetrySource,
    secondary: &dyn TelemetrySource,
    pri_dur: u64,
    offset_ns: i64,
    rate_ppm: f64,
) -> (Vec<VideoFileRef>, Option<Vec<u64>>, Option<VideoTimeline>) {
    let videos = extract_video_files(secondary, true);
    if videos.is_empty() {
        return (
            primary.video_files().to_vec(),
            primary.video_presentation_times_ns().map(ToOwned::to_owned),
            primary.video_timeline().cloned(),
        );
    }

    let scale = 1.0 + rate_ppm * 1e-6;
    let vpts = secondary
        .video_presentation_times_ns()
        .map(ToOwned::to_owned);

    // Case 1: Secondary already carries a normalized VideoTimeline.
    if let Some(sec_tl) = secondary.video_timeline() {
        let mut segments = Vec::new();
        for seg in sec_tl.segments() {
            let mut points = Vec::with_capacity(seg.points.len());
            for pt in &seg.points {
                let t_host = (scale * pt.telemetry_time_ns as f64 + offset_ns as f64).round();
                if t_host >= 0.0 && t_host <= pri_dur as f64 {
                    points.push(VideoSyncPoint {
                        telemetry_time_ns: t_host as u64,
                        presentation_time_ns: pt.presentation_time_ns,
                    });
                }
            }
            if points.len() >= 2 {
                segments.push(VideoSyncSegment {
                    file_index: seg.file_index,
                    points,
                });
            }
        }
        if let Ok(timeline) = VideoTimeline::from_segments(segments) {
            return (videos, vpts, Some(timeline));
        }
    }

    // Case 2: Secondary uses linear `vo` + `vpts` (e.g. AiM SmartyCam MP4).
    let file_index = videos[0].index;
    let sec_vo = secondary.video_presentation_offset_ns().unwrap_or(0) as f64;
    let (pts_min, pts_max) = match vpts.as_deref() {
        Some([first, .., last]) if last > first => (*first as f64, *last as f64),
        _ => (0.0, source_duration_ns(secondary) as f64),
    };

    // Secondary telemetry times corresponding to [pts_min, pts_max].
    let t_sec_0 = pts_min - sec_vo;
    let t_sec_1 = pts_max - sec_vo;
    let t_host_0 = scale * t_sec_0 + offset_ns as f64;
    let t_host_1 = scale * t_sec_1 + offset_ns as f64;

    // Clip to valid non-negative host telemetry range [0, pri_dur].
    let clipped_h0 = t_host_0.max(0.0);
    let clipped_h1 = t_host_1.min(pri_dur as f64);
    if clipped_h1 <= clipped_h0 {
        return (videos, vpts, None);
    }

    let inv_scale = 1.0 / scale;
    let clipped_pts_0 = ((clipped_h0 - offset_ns as f64) * inv_scale + sec_vo).max(0.0);
    let clipped_pts_1 = ((clipped_h1 - offset_ns as f64) * inv_scale + sec_vo).max(clipped_pts_0);

    let p0 = VideoSyncPoint {
        telemetry_time_ns: clipped_h0.round() as u64,
        presentation_time_ns: clipped_pts_0.round() as u64,
    };
    let p1 = VideoSyncPoint {
        telemetry_time_ns: clipped_h1.round() as u64,
        presentation_time_ns: clipped_pts_1.round() as u64,
    };

    let timeline = if p1.telemetry_time_ns > p0.telemetry_time_ns {
        VideoTimeline::from_segments(vec![VideoSyncSegment {
            file_index,
            points: vec![p0, p1],
        }])
        .ok()
    } else {
        None
    };

    (videos, vpts, timeline)
}

fn primary_lacks_utc(primary: &dyn TelemetrySource) -> bool {
    let tz = resolve_timezone(primary);
    resolve_utc_start_ns(primary, &tz).is_none()
}

fn secondary_gps_utc(secondary: &dyn TelemetrySource) -> Option<u64> {
    let tz = resolve_timezone(secondary);
    resolve_utc_start_ns(secondary, &tz)
}

#[cfg(test)]
mod tests {
    use super::*;
    use motorsport_telemetry_core::{SampleType, UnitSource};

    struct SyntheticSource {
        path: String,
        format: &'static str,
        channels: Vec<Channel>,
        data: Vec<Vec<u8>>,
        utc_start_ns: Option<u64>,
        timezone: String,
        video_files: Vec<VideoFileRef>,
        vpts: Option<Vec<u64>>,
        vo: Option<i128>,
    }

    impl TelemetrySource for SyntheticSource {
        fn path(&self) -> &str {
            &self.path
        }
        fn format(&self) -> &'static str {
            self.format
        }
        fn channels(&self) -> &[Channel] {
            &self.channels
        }
        fn decode(&self, channel_index: usize, chunk_index: usize, local_index: u64) -> f64 {
            let ch = &self.channels[channel_index];
            let chunk = &ch.chunks[chunk_index];
            sample_bytes(&self.data[channel_index], chunk, local_index, 8)
                .and_then(|b| SampleType::F64.decode_le(b))
                .unwrap_or(f64::NAN)
        }
        fn sample_times(&self, _channel_index: usize) -> SampleTimes<'_> {
            SampleTimes::Grid
        }
        fn utc_start_ns(&self) -> Option<u64> {
            self.utc_start_ns
        }
        fn timezone(&self) -> String {
            self.timezone.clone()
        }
        fn video_files(&self) -> &[VideoFileRef] {
            &self.video_files
        }
        fn video_presentation_times_ns(&self) -> Option<&[u64]> {
            self.vpts.as_deref()
        }
        fn video_presentation_offset_ns(&self) -> Option<i128> {
            self.vo
        }
    }

    fn make_channel(
        id: u32,
        name: &str,
        unit: &str,
        period_ns: u64,
        values: &[f64],
    ) -> (Channel, Vec<u8>) {
        let mut bytes = Vec::with_capacity(values.len() * 8);
        for &v in values {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        let sample_count = values.len() as u64;
        let ch = Channel {
            id,
            name: name.to_owned(),
            unit: unit.to_owned(),
            unit_source: UnitSource::Declared,
            sample_type: SampleType::F64,
            chunks: vec![Chunk {
                sample_period_ns: period_ns,
                sample_count,
                data_ptr: 0,
                sample_base: 0,
                time_base_ns: 0,
            }],
            sample_count,
            duration_ns: sample_count * period_ns,
        };
        (ch, bytes)
    }

    fn driving_profile(t_s: f64) -> (f64, f64) {
        // Sharp non-periodic driving profile (varying lap lengths + braking edges).
        let phase = t_s * 0.13 + 0.0004 * t_s * t_s;
        let speed = 50.0
            + 20.0 * phase.sin()
            + 12.0 * (t_s * 0.43 + 0.0007 * t_s * t_s).cos()
            + 7.0 * (t_s * 2.13).sin().signum() * (t_s * 0.37).sin().abs();
        let throttle = if (t_s * 0.29 + 0.0005 * t_s * t_s).sin() > 0.1 {
            1.0
        } else {
            0.0
        };
        (speed, throttle)
    }

    #[test]
    fn affine_alignment_recovers_offset_skew_gps_utc_and_vmap() {
        let true_offset_s = 37.42;
        let true_ppm = 95.0;
        let scale = 1.0 + true_ppm * 1e-6;

        // Primary: 700 s at 50 Hz, no GPS, no UTC, no video.
        let pri_period = 20_000_000u64;
        let pri_n = 700 * 50;
        let mut pri_speed = Vec::with_capacity(pri_n);
        let mut pri_throttle = Vec::with_capacity(pri_n);
        for i in 0..pri_n {
            let t = i as f64 * 0.02;
            let (s, th) = driving_profile(t);
            pri_speed.push(s);
            pri_throttle.push(th);
        }
        let (c0, d0) = make_channel(0, "Speed_Ref", "m/s", pri_period, &pri_speed);
        let (c1, d1) = make_channel(1, "Throttle_Pedal", "%", pri_period, &pri_throttle);
        let primary = SyntheticSource {
            path: "primary.pds".to_owned(),
            format: "pds",
            channels: vec![c0, c1],
            data: vec![d0, d1],
            utc_start_ns: None,
            timezone: String::new(),
            video_files: Vec::new(),
            vpts: None,
            vo: None,
        };

        // Secondary: 600 s at 25 Hz, shifted by true_offset_s and skewed by +95 ppm,
        // carrying GPS Latitude/Longitude, discrete GPS Satellites, UTC, and video.
        let sec_period = 40_000_000u64;
        let sec_n = 600 * 25;
        let mut sec_speed = Vec::with_capacity(sec_n);
        let mut sec_throttle = Vec::with_capacity(sec_n);
        let mut sec_lat = Vec::with_capacity(sec_n);
        let mut sec_sats = Vec::with_capacity(sec_n);
        for i in 0..sec_n {
            let t_sec = i as f64 * 0.04;
            let t_pri = scale * t_sec + true_offset_s;
            let (s, th) = driving_profile(t_pri);
            sec_speed.push(s * 3.6); // km/h to verify unit-invariant z-score
            sec_throttle.push(th * 100.0);
            sec_lat.push(29.18 + t_sec * 1e-5);
            sec_sats.push(if i < sec_n / 2 { 10.0 } else { 12.0 });
        }
        let (s0, sd0) = make_channel(0, "Speed_Wspd_App", "km/h", sec_period, &sec_speed);
        let (s1, sd1) = make_channel(1, "Pedal_Pos", "%", sec_period, &sec_throttle);
        let (s2, sd2) = make_channel(2, "GPS Latitude", "deg", sec_period, &sec_lat);
        let (s3, sd3) = make_channel(3, "GPS Satellites", "", sec_period, &sec_sats);
        let (s4, sd4) = make_channel(4, "Charger Status L", "", sec_period, &sec_sats);
        let (s5, sd5) = make_channel(5, "Master_Clock", "s", sec_period, &sec_sats);
        let (s6, sd6) = make_channel(6, "Input_Voltage", "V", sec_period, &sec_sats);

        let dir = tempfile::tempdir().unwrap();
        let video_path = dir.path().join("secondary.MP4");
        let video_payload = b"synthetic-mp4-bytes-for-blake3-hash";
        std::fs::write(&video_path, video_payload).unwrap();
        let expected_b3 = *blake3::hash(video_payload).as_bytes();

        let sec_utc = 1_796_951_791_000_000_000u64;
        let secondary = SyntheticSource {
            path: video_path.to_string_lossy().into_owned(),
            format: "aimd",
            channels: vec![s0, s1, s2, s3, s4, s5, s6],
            data: vec![sd0, sd1, sd2, sd3, sd4, sd5, sd6],
            utc_start_ns: Some(sec_utc),
            timezone: "America/New_York".to_owned(),
            video_files: vec![VideoFileRef {
                filename: "secondary.MP4".to_owned(),
                index: 1,
                blake3: None,
                frame_count: 9000,
                presentation_offset_ns: Some(100_000_000),
            }],
            vpts: Some(vec![0, 300_000_000_000]),
            vo: Some(100_000_000),
        };

        let merged = merge_sources(primary, &secondary, &MergeOptions::default()).unwrap();
        let report = merged.alignment();
        assert!(report.matched, "expected match: {report:?}");
        assert!(
            ((report.offset_ns as f64 / 1e9) - true_offset_s).abs() < 0.02,
            "offset {}s != {true_offset_s}s",
            report.offset_ns as f64 / 1e9
        );
        assert!(
            (report.rate_ppm - true_ppm).abs() < 15.0,
            "rate_ppm {} != {true_ppm}",
            report.rate_ppm
        );
        assert!(report.rms_residual_ms < 5.0);

        // Diagnostic channels skipped; overlapping driving roles skipped; GPS kept.
        let added = merged.added_channels();
        assert!(added.contains(&"GPS Latitude"));
        assert!(added.contains(&"GPS Satellites"));
        assert!(!added.contains(&"Charger Status L"));
        assert!(!added.contains(&"Master_Clock"));
        assert!(!added.contains(&"Input_Voltage"));
        assert!(!added.contains(&"Speed_Wspd_App"));

        // Discrete channel preserves exact integer values (no fractional interpolation).
        let sats_idx = names::find(merged.channels(), &["gpssatellites"]).unwrap();
        for local in 0..merged.channels()[sats_idx].sample_count {
            let v = merged.decode(sats_idx, 0, local);
            if v.is_finite() {
                assert!(v == 10.0 || v == 12.0, "unexpected interpolated sats {v}");
            }
        }

        // UTC recovered accurately, BLAKE3 populated, stale `po` cleared in favor of `vmap`.
        let expected_utc = sec_utc - (true_offset_s * 1e9) as u64;
        let got_utc = merged.utc_start_ns().expect("utc should be recovered");
        assert!(got_utc.abs_diff(expected_utc) < 25_000_000);
        assert_eq!(merged.video_files()[0].presentation_offset_ns, None);
        assert_eq!(merged.video_files()[0].blake3, Some(expected_b3));
        assert!(merged.video_presentation_offset_ns().is_none());
        assert!(merged.video_timeline().is_some());

        // Merge provenance and video hash survive an MTJ write -> convert rewrite round-trip.
        let first_mtj = dir.path().join("merged.telemetry");
        let rewritten_mtj = dir.path().join("rewritten.telemetry");
        telemetry_format::write_telemetry(&merged, &first_mtj).unwrap();
        let opened = telemetry_format::JsonlRecording::open(&first_mtj).unwrap();
        let (passed, _) = telemetry_passes::apply_registry(&opened).unwrap();
        telemetry_format::write_telemetry(&passed, &rewritten_mtj).unwrap();
        let final_doc = telemetry_format::JsonlRecording::open(&rewritten_mtj).unwrap();
        assert_eq!(final_doc.video_files()[0].blake3, Some(expected_b3));
        assert!(final_doc.extra_metadata().contains_key("merge"));
        assert_eq!(
            final_doc.extra_metadata()["merge"]["secondary_format"],
            json!("aimd")
        );
    }

    #[test]
    fn uncorrelated_recordings_are_rejected() {
        let period = 20_000_000u64;
        let n = 300 * 50;
        let pri_speed: Vec<f64> = (0..n)
            .map(|i| driving_profile(f64::from(i) * 0.02).0)
            .collect();
        let sec_speed: Vec<f64> = (0..n)
            .map(|i| {
                let t = f64::from(i) * 0.02;
                40.0 + 15.0 * (t * 0.61).cos() + 10.0 * (t * 1.97).sin()
            })
            .collect();
        let (c0, d0) = make_channel(0, "Speed_Ref", "m/s", period, &pri_speed);
        let (s0, sd0) = make_channel(0, "Speed_Wspd_App", "m/s", period, &sec_speed);
        let primary = SyntheticSource {
            path: "a.pds".to_owned(),
            format: "pds",
            channels: vec![c0],
            data: vec![d0],
            utc_start_ns: None,
            timezone: String::new(),
            video_files: Vec::new(),
            vpts: None,
            vo: None,
        };
        let secondary = SyntheticSource {
            path: "b.MP4".to_owned(),
            format: "aimd",
            channels: vec![s0],
            data: vec![sd0],
            utc_start_ns: None,
            timezone: String::new(),
            video_files: Vec::new(),
            vpts: None,
            vo: None,
        };

        let report = align_sources(&primary, &secondary, &MergeOptions::default()).unwrap();
        assert!(!report.matched, "uncorrelated sources must be rejected");
        assert!(report.rejection_reason.is_some());
    }
}
