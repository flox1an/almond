use prometheus::{IntCounter, IntCounterVec, IntGauge, IntGaugeVec, Opts, Registry};
use std::path::Path;
use tracing::warn;

/// Container for all Prometheus metrics
#[derive(Clone)]
pub struct Metrics {
    pub registry: Registry,
    pub files_uploaded: IntCounter,
    pub files_downloaded: IntCounter,
    pub storage_bytes: IntGauge,
    pub total_files: IntGauge,
    pub served_bytes: IntCounter,
    pub downloaded_from_upstream_bytes: IntCounterVec,
    pub upstream_requests_coalesced: IntCounter,
    pub free_disk_space: IntGauge,
    pub max_total_files: IntGauge,
    pub max_storage_bytes: IntGauge,
    pub max_age: IntGauge,
    pub feature_enabled: IntGaugeVec,
    pub storage_usage_percent: IntGauge,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    /// Initialize all Prometheus metrics
    #[must_use]
    pub fn new() -> Self {
        let registry = Registry::new();

        let files_uploaded = IntCounter::with_opts(Opts::new(
            "almond_files_uploaded_total",
            "Total number of files uploaded",
        ))
        .expect("Failed to create metrics_files_uploaded counter");
        registry
            .register(Box::new(files_uploaded.clone()))
            .expect("Failed to register metrics_files_uploaded");

        let files_downloaded = IntCounter::with_opts(Opts::new(
            "almond_files_downloaded_total",
            "Total number of files downloaded",
        ))
        .expect("Failed to create metrics_files_downloaded counter");
        registry
            .register(Box::new(files_downloaded.clone()))
            .expect("Failed to register metrics_files_downloaded");

        let storage_bytes = IntGauge::with_opts(Opts::new(
            "almond_storage_bytes",
            "Total storage used in bytes",
        ))
        .expect("Failed to create metrics_storage_bytes gauge");
        registry
            .register(Box::new(storage_bytes.clone()))
            .expect("Failed to register metrics_storage_bytes");

        let total_files = IntGauge::with_opts(Opts::new(
            "almond_total_files",
            "Total number of files stored",
        ))
        .expect("Failed to create metrics_total_files gauge");
        registry
            .register(Box::new(total_files.clone()))
            .expect("Failed to register metrics_total_files");

        let served_bytes = IntCounter::with_opts(Opts::new(
            "almond_served_bytes",
            "Total bytes served to users",
        ))
        .expect("Failed to create metrics_served_bytes counter");
        registry
            .register(Box::new(served_bytes.clone()))
            .expect("Failed to register metrics_served_bytes");

        let downloaded_from_upstream_bytes = IntCounterVec::new(
            Opts::new(
                "almond_downloaded_from_upstream_bytes",
                "Total bytes downloaded from upstream servers",
            ),
            &["upstream"],
        )
        .expect("Failed to create metrics_downloaded_from_upstream_bytes counter");
        registry
            .register(Box::new(downloaded_from_upstream_bytes.clone()))
            .expect("Failed to register metrics_downloaded_from_upstream_bytes");

        let upstream_requests_coalesced = IntCounter::with_opts(Opts::new(
            "almond_upstream_requests_coalesced_total",
            "Requests served from an existing upstream fetch",
        ))
        .expect("Failed to create upstream_requests_coalesced counter");
        registry
            .register(Box::new(upstream_requests_coalesced.clone()))
            .expect("Failed to register upstream_requests_coalesced counter");

        let free_disk_space = IntGauge::with_opts(Opts::new(
            "almond_free_disk_space_bytes",
            "Free disk space in bytes",
        ))
        .expect("Failed to create metrics_free_disk_space gauge");
        registry
            .register(Box::new(free_disk_space.clone()))
            .expect("Failed to register metrics_free_disk_space");

        let max_total_files = IntGauge::with_opts(Opts::new(
            "almond_max_total_files",
            "Maximum total number of files allowed (0 = unlimited)",
        ))
        .expect("Failed to create metrics_max_total_files gauge");
        registry
            .register(Box::new(max_total_files.clone()))
            .expect("Failed to register metrics_max_total_files");

        let max_storage_bytes = IntGauge::with_opts(Opts::new(
            "almond_max_storage_bytes",
            "Maximum total storage in bytes allowed (0 = unlimited)",
        ))
        .expect("Failed to create metrics_max_storage_bytes gauge");
        registry
            .register(Box::new(max_storage_bytes.clone()))
            .expect("Failed to register metrics_max_storage_bytes");

        let max_age = IntGauge::with_opts(Opts::new("almond_max_age", "Maximum file age in days"))
            .expect("Failed to create metrics_max_age gauge");
        registry
            .register(Box::new(max_age.clone()))
            .expect("Failed to register metrics_max_age");

        let feature_enabled = IntGaugeVec::new(
            Opts::new(
                "almond_feature_enabled",
                "Feature enabled status (0=off, 1=wot, 2=public)",
            ),
            &["feature"],
        )
        .expect("Failed to create metrics_feature_enabled gauge");
        registry
            .register(Box::new(feature_enabled.clone()))
            .expect("Failed to register metrics_feature_enabled");

        let storage_usage_percent = IntGauge::with_opts(Opts::new(
            "almond_storage_usage_percent",
            "Storage usage as a percentage (0-100)",
        ))
        .expect("Failed to create metrics_storage_usage_percent gauge");
        registry
            .register(Box::new(storage_usage_percent.clone()))
            .expect("Failed to register metrics_storage_usage_percent");

        Self {
            registry,
            files_uploaded,
            files_downloaded,
            storage_bytes,
            total_files,
            served_bytes,
            downloaded_from_upstream_bytes,
            upstream_requests_coalesced,
            free_disk_space,
            max_total_files,
            max_storage_bytes,
            max_age,
            feature_enabled,
            storage_usage_percent,
        }
    }

    /// Update gauge-style metrics from current state.
    ///
    /// `files_uploaded` / `files_downloaded` are counters incremented at the
    /// point of the event (see `track_upload_stats` / `track_download_stats`),
    /// not mirrored from a separate tally.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &self,
        total_size_bytes: u64,
        total_files: usize,
        max_total_files: usize,
        max_total_size: u64,
        max_file_age_days: u64,
        upload_dir: &Path,
    ) {
        self.storage_bytes.set(total_size_bytes as i64);
        self.total_files.set(total_files as i64);

        // Update config metrics
        self.max_total_files.set(max_total_files as i64);
        self.max_storage_bytes.set(max_total_size as i64);
        self.max_age.set(max_file_age_days as i64);

        // Calculate and update free disk space
        let free_disk_space_bytes = match fs4::free_space(upload_dir) {
            Ok(free) => free,
            Err(e) => {
                warn!("Failed to get free disk space: {}", e);
                0
            }
        };
        self.free_disk_space.set(free_disk_space_bytes as i64);

        // Calculate and update storage usage percentage
        let storage_usage_percent = if max_total_size > 0 {
            ((total_size_bytes as f64 / max_total_size as f64) * 100.0) as i64
        } else {
            0
        };
        self.storage_usage_percent.set(storage_usage_percent);
    }

    /// Record a completed download.
    pub fn track_download(&self, bytes: u64) {
        self.files_downloaded.inc();
        self.served_bytes.inc_by(bytes);
    }

    /// Record a completed upload.
    pub fn track_upload(&self) {
        self.files_uploaded.inc();
    }

    /// Track bytes downloaded from an upstream server
    pub fn track_upstream_download(&self, upstream_url: &str, bytes: u64) {
        // Extract hostname from URL for the metric label
        let upstream_host = upstream_url
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap_or("unknown");

        self.downloaded_from_upstream_bytes
            .with_label_values(&[upstream_host])
            .inc_by(bytes);
    }

    pub fn track_coalesced_request(&self) {
        self.upstream_requests_coalesced.inc();
    }

    /// Update feature flag metrics
    pub fn update_feature_flags(
        &self,
        upload: &crate::models::FeatureMode,
        mirror: &crate::models::FeatureMode,
        custom_upstream: &crate::models::FeatureMode,
    ) {
        // Map FeatureMode to numeric values: 0=off, 1=wot, 2=public, 3=dvm
        let to_metric_value = |mode: &crate::models::FeatureMode| -> i64 {
            match mode {
                crate::models::FeatureMode::Off => 0,
                crate::models::FeatureMode::Wot => 1,
                crate::models::FeatureMode::Public => 2,
                crate::models::FeatureMode::Dvm => 3,
            }
        };

        self.feature_enabled
            .with_label_values(&["upload"])
            .set(to_metric_value(upload));
        self.feature_enabled
            .with_label_values(&["mirror"])
            .set(to_metric_value(mirror));
        self.feature_enabled
            .with_label_values(&["custom_upstream"])
            .set(to_metric_value(custom_upstream));
    }
}

#[cfg(test)]
mod tests {
    use super::Metrics;

    #[test]
    fn coalesced_request_counter_is_registered_and_incremented() {
        let metrics = Metrics::new();
        assert_eq!(metrics.upstream_requests_coalesced.get(), 0);

        metrics.track_coalesced_request();

        assert_eq!(metrics.upstream_requests_coalesced.get(), 1);
        assert!(metrics
            .registry
            .gather()
            .iter()
            .any(|family| family.name() == "almond_upstream_requests_coalesced_total"));
    }

    fn gauge_value(metrics: &Metrics, family: &str, label: Option<(&str, &str)>) -> f64 {
        let families = metrics.registry.gather();
        let family = families.iter().find(|f| f.name() == family).unwrap();
        let metric = family
            .get_metric()
            .iter()
            .find(|m| {
                label.is_none_or(|(k, v)| {
                    m.get_label()
                        .iter()
                        .any(|l| l.name() == k && l.value() == v)
                })
            })
            .unwrap();
        metric
            .get_gauge()
            .value
            .or(metric.get_counter().value)
            .unwrap()
    }

    #[test]
    fn upstream_bytes_are_labelled_by_host_without_scheme_or_path() {
        let metrics = Metrics::new();
        metrics.track_upstream_download("https://cdn.example.com/a/b.mp4", 10);
        metrics.track_upstream_download("http://cdn.example.com:8080/x", 5);
        metrics.track_upstream_download("cdn.example.com/y", 7);

        assert_eq!(
            metrics
                .downloaded_from_upstream_bytes
                .with_label_values(&["cdn.example.com"])
                .get(),
            17
        );
        assert_eq!(
            metrics
                .downloaded_from_upstream_bytes
                .with_label_values(&["cdn.example.com:8080"])
                .get(),
            5
        );
    }

    #[test]
    fn completed_downloads_count_files_and_bytes_and_uploads_count_files() {
        let metrics = Metrics::new();
        metrics.track_download(100);
        metrics.track_download(50);
        metrics.track_upload();
        assert_eq!(metrics.files_downloaded.get(), 2);
        assert_eq!(metrics.served_bytes.get(), 150);
        assert_eq!(metrics.files_uploaded.get(), 1);
    }

    #[test]
    fn feature_flags_are_exported_as_the_documented_numeric_modes() {
        use crate::models::FeatureMode::{Dvm, Off, Public, Wot};
        let metrics = Metrics::new();
        metrics.update_feature_flags(&Off, &Wot, &Dvm);
        let value = |name| gauge_value(&metrics, "almond_feature_enabled", Some(("feature", name)));
        assert_eq!(value("upload"), 0.0);
        assert_eq!(value("mirror"), 1.0);
        assert_eq!(value("custom_upstream"), 3.0);

        metrics.update_feature_flags(&Public, &Public, &Public);
        assert_eq!(value("upload"), 2.0);
    }

    #[test]
    fn storage_usage_is_a_truncated_percentage_and_zero_without_a_limit() {
        let metrics = Metrics::new();
        let dir = std::env::temp_dir();
        metrics.update(1_999, 7, 100, 4_000, 30, &dir);
        assert_eq!(metrics.storage_bytes.get(), 1_999);
        assert_eq!(metrics.total_files.get(), 7);
        assert_eq!(metrics.max_total_files.get(), 100);
        assert_eq!(metrics.max_storage_bytes.get(), 4_000);
        assert_eq!(metrics.max_age.get(), 30);
        assert_eq!(metrics.storage_usage_percent.get(), 49);
        assert!(metrics.free_disk_space.get() > 0);

        // No size limit configured: never divide by zero.
        metrics.update(1_999, 7, 0, 0, 0, &dir);
        assert_eq!(metrics.storage_usage_percent.get(), 0);
    }

    #[test]
    fn an_unreadable_data_dir_reports_zero_free_space_instead_of_failing() {
        let metrics = Metrics::new();
        metrics.update(
            0,
            0,
            0,
            0,
            0,
            std::path::Path::new("/definitely/not/a/real/path"),
        );
        assert_eq!(metrics.free_disk_space.get(), 0);
    }
}
