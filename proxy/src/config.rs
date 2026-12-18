use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ProxyConfig {
    pub listen_addr: String,
    pub db_path: PathBuf,
    pub artifacts_dir: PathBuf,
    pub replay_runner_url: String,
    pub default_upstream_url: String,
    pub write_queue_capacity: usize,
    pub compress_threshold_bytes: usize,
}

impl ProxyConfig {
    pub fn from_env() -> Self {
        let data_dir = env::var("TT_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("./data"));

        let db_path = env::var("TT_DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| data_dir.join("traces.db"));

        let artifacts_dir = env::var("TT_ARTIFACTS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| data_dir.join("artifacts"));

        let listen_addr = env::var("TT_LISTEN_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".into());
        let replay_runner_url =
            env::var("TT_RUNNER_URL").unwrap_or_else(|_| "http://127.0.0.1:8081".into());
        let default_upstream_url = env::var("TT_DEFAULT_UPSTREAM")
            .unwrap_or_else(|_| "http://127.0.0.1:8081/mock-upstream".into());

        let write_queue_capacity = env::var("TT_WRITE_QUEUE_CAPACITY")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1024);

        let compress_threshold_bytes = env::var("TT_COMPRESS_THRESHOLD_BYTES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8192);

        Self {
            listen_addr,
            db_path,
            artifacts_dir,
            replay_runner_url,
            default_upstream_url,
            write_queue_capacity,
            compress_threshold_bytes,
        }
    }
}

/// Estimates USD cost from common LLM model pricing (per 1M tokens).
pub fn estimate_cost_usd(model: Option<&str>, input_tokens: i64, output_tokens: i64) -> f64 {
    let m = model.unwrap_or("").to_lowercase();
    let (in_per_m, out_per_m) = if m.contains("gpt-4o-mini") || m.contains("gemini-2.0-flash") {
        (0.15, 0.60)
    } else if m.contains("gpt-4o") {
        (2.50, 10.00)
    } else if m.contains("claude-3-5-sonnet") || m.contains("claude-sonnet") {
        (3.00, 15.00)
    } else if m.contains("claude-3-5-haiku") || m.contains("claude-haiku") {
        (0.80, 4.00)
    } else if m.contains("o1") || m.contains("o3") {
        (10.00, 40.00)
    } else if m.is_empty() {
        (0.0, 0.0)
    } else {
        // Conservative default for unknown LLM models
        (1.00, 3.00)
    };

    let cost = (input_tokens as f64 / 1_000_000.0) * in_per_m
        + (output_tokens as f64 / 1_000_000.0) * out_per_m;
    (cost * 1_000_000.0).round() / 1_000_000.0
}
