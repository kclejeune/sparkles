//! HTTP and tonic share the generated OTLP messages and the same admission path.
use crate::{
    Collector, Error,
    mapping::Map,
    proto::collector::{
        logs::v1::{logs_service_server::LogsService, *},
        metrics::v1::{metrics_service_server::MetricsService, *},
        trace::v1::{trace_service_server::TraceService, *},
    },
};
use prost::Message;
use serde::de::DeserializeOwned;
use tonic::{Request, Response, Status};

#[derive(Clone, Copy)]
pub enum Signal {
    Traces,
    Logs,
    Metrics,
}

const PRESSURE: &str = "normal telemetry shed under memory pressure";

impl Collector {
    fn submit(&self, signal: Signal, input: impl Map) -> Result<i64, Error> {
        self.admit(input.map(&self.0.config)?, signal)
    }
    pub fn export(&self, signal: Signal, json: bool, bytes: &[u8]) -> Result<Vec<u8>, Error> {
        if bytes.len() > self.0.config.payload {
            return Err(Error::Invalid);
        }
        if !self.is_available() {
            return Err(Error::Busy);
        }
        fn decode<T: Message + Default + DeserializeOwned>(
            bytes: &[u8],
            json: bool,
        ) -> Result<T, Error> {
            if json {
                serde_json::from_slice(bytes).map_err(|_| Error::Invalid)
            } else {
                T::decode(bytes).map_err(|_| Error::Invalid)
            }
        }
        macro_rules! handle {
            ($request:ty,$response:ident,$partial:ident,$field:ident,$name:literal)=>{{
                let n=self.submit(signal,decode::<$request>(bytes,json)?)?;
                if json {
                    Ok(if n==0 {b"{}".to_vec()} else {
                        serde_json::to_vec(&serde_json::json!({"partialSuccess":{$name:n.to_string(),"errorMessage":PRESSURE}})).unwrap()
                    })
                } else {
                    Ok($response{partial_success:(n>0).then(||$partial{$field:n,error_message:PRESSURE.into()})}.encode_to_vec())
                }
            }}
        }
        match signal {
            Signal::Traces => handle!(
                ExportTraceServiceRequest,
                ExportTraceServiceResponse,
                ExportTracePartialSuccess,
                rejected_spans,
                "rejectedSpans"
            ),
            Signal::Logs => handle!(
                ExportLogsServiceRequest,
                ExportLogsServiceResponse,
                ExportLogsPartialSuccess,
                rejected_log_records,
                "rejectedLogRecords"
            ),
            Signal::Metrics => handle!(
                ExportMetricsServiceRequest,
                ExportMetricsServiceResponse,
                ExportMetricsPartialSuccess,
                rejected_data_points,
                "rejectedDataPoints"
            ),
        }
    }
}

macro_rules! service {
    ($trait:ident,$signal:ident,$request:ty,$response:ident,$partial:ident,$field:ident) => {
        #[tonic::async_trait]
        impl $trait for Collector {
            async fn export(
                &self,
                request: Request<$request>,
            ) -> Result<Response<$response>, Status> {
                let n =
                    self.submit(Signal::$signal, request.into_inner())
                        .map_err(|e| match e {
                            Error::Invalid => Status::invalid_argument("invalid OTLP export"),
                            _ => Status::unavailable("collector under pressure"),
                        })?;
                Ok(Response::new($response {
                    partial_success: (n > 0).then(|| $partial {
                        $field: n,
                        error_message: PRESSURE.into(),
                    }),
                }))
            }
        }
    };
}
service!(
    TraceService,
    Traces,
    ExportTraceServiceRequest,
    ExportTraceServiceResponse,
    ExportTracePartialSuccess,
    rejected_spans
);
service!(
    LogsService,
    Logs,
    ExportLogsServiceRequest,
    ExportLogsServiceResponse,
    ExportLogsPartialSuccess,
    rejected_log_records
);
service!(
    MetricsService,
    Metrics,
    ExportMetricsServiceRequest,
    ExportMetricsServiceResponse,
    ExportMetricsPartialSuccess,
    rejected_data_points
);
