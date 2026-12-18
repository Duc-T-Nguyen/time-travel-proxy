use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::models::ArtifactRecord;

const SENSITIVE_HEADERS: &[&str] = &[
    "authorization",
    "x-api-key",
    "api-key",
    "x-auth-token",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-goog-api-key",
    "anthropic-api-key",
];

const VOLATILE_FIELDS: &[&str] = &[
    "request_id",
    "x-request-id",
    "x-correlation-id",
    "trace_id",
    "traceparent",
    "timestamp",
    "created",
    "created_at",
    "created_at_ms",
    "system_fingerprint",
    "date",
    "cf-ray",
    "x-ratelimit-remaining-requests",
    "x-ratelimit-reset-requests",
    "x-ratelimit-remaining-tokens",
    "x-ratelimit-reset-tokens",
    "x-tt-run-id",
    "x-tt-step-index",
    "x-tt-parent-step-id",
    "user-agent",
    "content-length",
    "host",
];

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Redacts sensitive authentication headers before any artifact persistence.
pub fn redact_headers(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    headers
        .iter()
        .map(|(k, v)| {
            let lower = k.to_ascii_lowercase();
            if SENSITIVE_HEADERS.contains(&lower.as_str()) {
                (lower, "[REDACTED]".to_string())
            } else {
                (lower, v.clone())
            }
        })
        .collect()
}

/// Recursively canonicalizes JSON by sorting object keys and dropping volatile metadata fields.
pub fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sorted: BTreeMap<String, Value> = BTreeMap::new();
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if VOLATILE_FIELDS.contains(&lower.as_str())
                    || SENSITIVE_HEADERS.contains(&lower.as_str())
                {
                    continue;
                }
                sorted.insert(k.clone(), canonicalize_json(v));
            }
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}

/// Computes canonical SHA-256 content hash ignoring volatile/non-semantic metadata when JSON.
pub fn compute_canonical_hash(payload: &[u8]) -> String {
    let mut hasher = Sha256::new();
    if let Ok(parsed) = serde_json::from_slice::<Value>(payload) {
        let canonical = canonicalize_json(&parsed);
        if let Ok(serialized) = serde_json::to_vec(&canonical) {
            hasher.update(&serialized);
            return hex::encode(hasher.finalize());
        }
    }
    hasher.update(payload);
    hex::encode(hasher.finalize())
}

#[derive(Debug, Clone)]
pub struct ArtifactStore {
    artifacts_dir: PathBuf,
    compress_threshold_bytes: usize,
}

impl ArtifactStore {
    pub fn new(artifacts_dir: PathBuf, compress_threshold_bytes: usize) -> std::io::Result<Self> {
        fs::create_dir_all(&artifacts_dir)?;
        Ok(Self {
            artifacts_dir,
            compress_threshold_bytes,
        })
    }

    pub fn artifacts_dir(&self) -> &Path {
        &self.artifacts_dir
    }

    /// Writes payload content-addressed by canonical SHA-256 hash.
    /// Uses atomic temp-file + rename so concurrent writers never corrupt artifacts.
    pub fn write_artifact(
        &self,
        payload: &[u8],
        media_type: &str,
        known_hash: Option<&str>,
    ) -> std::io::Result<ArtifactRecord> {
        let hash = known_hash
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| compute_canonical_hash(payload));

        let should_compress = payload.len() >= self.compress_threshold_bytes;
        let filename = if should_compress {
            format!("{hash}.json.gz")
        } else {
            format!("{hash}.json")
        };
        let storage_rel_path = format!("artifacts/{filename}");
        let full_path = self.artifacts_dir.join(&filename);

        // Deduplicate if either compressed or uncompressed already exists
        let alt_filename = if should_compress {
            format!("{hash}.json")
        } else {
            format!("{hash}.json.gz")
        };
        let alt_path = self.artifacts_dir.join(&alt_filename);
        if full_path.exists() {
            return Ok(ArtifactRecord {
                artifact_hash: hash,
                storage_rel_path,
                byte_size: payload.len() as i64,
                media_type: media_type.to_string(),
                is_compressed: if should_compress { 1 } else { 0 },
                created_at_ms: now_ms(),
            });
        }
        if alt_path.exists() {
            let alt_compressed = alt_filename.ends_with(".gz");
            return Ok(ArtifactRecord {
                artifact_hash: hash,
                storage_rel_path: format!("artifacts/{alt_filename}"),
                byte_size: payload.len() as i64,
                media_type: media_type.to_string(),
                is_compressed: if alt_compressed { 1 } else { 0 },
                created_at_ms: now_ms(),
            });
        }

        let tmp_name = format!(".tmp-{}-{}", hash, uuid::Uuid::new_v4());
        let tmp_path = self.artifacts_dir.join(tmp_name);

        if should_compress {
            let file = File::create(&tmp_path)?;
            let mut encoder = GzEncoder::new(file, Compression::default());
            encoder.write_all(payload)?;
            encoder.finish()?;
        } else {
            let mut file = File::create(&tmp_path)?;
            file.write_all(payload)?;
            file.sync_all()?;
        }

        fs::rename(&tmp_path, &full_path)?;

        Ok(ArtifactRecord {
            artifact_hash: hash,
            storage_rel_path,
            byte_size: payload.len() as i64,
            media_type: media_type.to_string(),
            is_compressed: if should_compress { 1 } else { 0 },
            created_at_ms: now_ms(),
        })
    }

    pub fn read_artifact(&self, record: &ArtifactRecord) -> std::io::Result<Vec<u8>> {
        let filename = Path::new(&record.storage_rel_path)
            .file_name()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad rel path"))?;
        let full_path = self.artifacts_dir.join(filename);
        let raw = fs::read(&full_path)?;
        if record.is_compressed == 1 || record.storage_rel_path.ends_with(".gz") {
            let mut decoder = GzDecoder::new(&raw[..]);
            let mut out = Vec::new();
            decoder.read_to_end(&mut out)?;
            Ok(out)
        } else {
            Ok(raw)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_redact_headers() {
        let mut h = BTreeMap::new();
        h.insert("Authorization".into(), "Bearer sk-secret-123".into());
        h.insert("X-API-Key".into(), "supersecret".into());
        h.insert("Content-Type".into(), "application/json".into());

        let redacted = redact_headers(&h);
        assert_eq!(redacted.get("authorization").unwrap(), "[REDACTED]");
        assert_eq!(redacted.get("x-api-key").unwrap(), "[REDACTED]");
        assert_eq!(redacted.get("content-type").unwrap(), "application/json");
    }

    #[test]
    fn test_canonical_hash_ignores_volatile_and_key_order() {
        let p1 = serde_json::to_vec(&json!({
            "model": "gpt-4o",
            "temperature": 0,
            "request_id": "req_111",
            "timestamp": 1700000001,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap();

        let p2 = serde_json::to_vec(&json!({
            "messages": [{"content": "hi", "role": "user"}],
            "temperature": 0,
            "model": "gpt-4o",
            "request_id": "req_999",
            "timestamp": 1799999999,
            "system_fingerprint": "fp_abc"
        }))
        .unwrap();

        assert_eq!(compute_canonical_hash(&p1), compute_canonical_hash(&p2));
    }
}
