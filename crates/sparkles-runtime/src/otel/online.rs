//! An exporter that sends nothing while the server is offline. The batches of that time
//! are dropped, since telemetry of an air-gapped server has nowhere to go and keeping it
//! would only fill the queue.

use opentelemetry::logs::Severity;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::logs::{LogBatch, LogExporter};
use opentelemetry_sdk::metrics::Temporality;
use opentelemetry_sdk::metrics::data::ResourceMetrics;
use opentelemetry_sdk::metrics::exporter::PushMetricExporter;
use opentelemetry_sdk::trace::{SpanData, SpanExporter};
use std::time::Duration;

#[derive(Debug)]
pub(super) struct Online<E>(pub E);

fn online() -> bool {
    sparkles::outbound::check_process_online().is_ok()
}

impl<E: SpanExporter> SpanExporter for Online<E> {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        if online() {
            self.0.export(batch).await
        } else {
            Ok(())
        }
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.0.shutdown_with_timeout(timeout)
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.0.force_flush()
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.0.set_resource(resource);
    }
}

impl<E: PushMetricExporter> PushMetricExporter for Online<E> {
    async fn export(&self, metrics: &ResourceMetrics) -> OTelSdkResult {
        if online() {
            self.0.export(metrics).await
        } else {
            Ok(())
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.0.force_flush()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.0.shutdown_with_timeout(timeout)
    }

    fn temporality(&self) -> Temporality {
        self.0.temporality()
    }
}

impl<E: LogExporter> LogExporter for Online<E> {
    async fn export(&self, batch: LogBatch<'_>) -> OTelSdkResult {
        if online() {
            self.0.export(batch).await
        } else {
            Ok(())
        }
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.0.shutdown_with_timeout(timeout)
    }

    fn event_enabled(&self, level: Severity, target: &str, name: Option<&str>) -> bool {
        self.0.event_enabled(level, target, name)
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.0.set_resource(resource);
    }
}
