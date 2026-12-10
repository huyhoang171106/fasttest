//! Lightweight Chrome trace profiler enabled by `FASTTEST_PROFILE=<file>`.

use std::path::PathBuf;
use std::time::Instant;

pub struct Profiler {
    path: Option<PathBuf>,
    origin: Instant,
    events: Vec<TraceEvent>,
}

struct TraceEvent {
    name: &'static str,
    ts_us: u64,
    dur_us: u64,
}

impl Profiler {
    pub fn from_env() -> Self {
        let path = std::env::var_os("FASTTEST_PROFILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self {
            path,
            origin: Instant::now(),
            events: Vec::with_capacity(16),
        }
    }

    pub fn record_span(&mut self, name: &'static str, start: Instant) {
        if self.path.is_none() {
            return;
        }
        let ts_us = start.saturating_duration_since(self.origin).as_micros() as u64;
        let dur_us = start.elapsed().as_micros() as u64;
        self.events.push(TraceEvent {
            name,
            ts_us,
            dur_us,
        });
    }

    pub fn flush(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let events: Vec<serde_json::Value> = self
            .events
            .iter()
            .map(|e| {
                serde_json::json!({
                    "name": e.name,
                    "cat": "fasttest",
                    "ph": "X",
                    "ts": e.ts_us,
                    "dur": e.dur_us,
                    "pid": 1,
                    "tid": 1,
                })
            })
            .collect();
        let doc = serde_json::json!({ "traceEvents": events });
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(f) = std::fs::File::create(path) {
            let _ = serde_json::to_writer(f, &doc);
        }
    }
}

impl Drop for Profiler {
    fn drop(&mut self) {
        self.flush();
    }
}
