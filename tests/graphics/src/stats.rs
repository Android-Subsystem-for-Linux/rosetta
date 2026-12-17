//! Deterministic checksum, latency percentiles, and JSONL serialization for `gfxbench`.

#[derive(Clone, Debug, Default)]
pub struct TimingStats {
    pub fps: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

impl TimingStats {
    pub fn from_samples_ns(samples: &[u64], total_ns: u64) -> Self {
        if samples.is_empty() {
            return Self::default();
        }
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        let to_ms = |ns: u64| (ns as f64) / 1_000_000.0;
        let pct = |p: f64| -> f64 {
            let n = sorted.len();
            let idx = (((n - 1) as f64) * p).round() as usize;
            to_ms(sorted[idx.min(n - 1)])
        };
        let fps = if total_ns > 0 {
            (samples.len() as f64) * 1_000_000_000.0 / (total_ns as f64)
        } else {
            0.0
        };
        Self {
            fps,
            p50_ms: pct(0.50),
            p95_ms: pct(0.95),
            p99_ms: pct(0.99),
            max_ms: to_ms(*sorted.last().unwrap_or(&0)),
        }
    }
}

pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub fn fnv1a64_extend(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub const FNV1A_INIT: u64 = 0xcbf2_9ce4_8422_2325;

#[derive(Clone, Debug)]
pub struct BenchRecord {
    pub case: String,
    pub ok: bool,
    pub checksum: u64,
    pub timing: TimingStats,
    pub gl_errors: u32,
    pub live_contexts: Option<u32>,
    pub target_contexts: Option<u32>,
    pub gbm_checksum: Option<u64>,
    pub error: Option<String>,
}

impl BenchRecord {
    pub fn completed(
        case: &str,
        checksum: u64,
        timing: TimingStats,
        gl_errors: u32,
        error: Option<String>,
    ) -> Self {
        Self {
            case: case.to_string(),
            ok: gl_errors == 0 && error.is_none(),
            checksum,
            timing,
            gl_errors,
            live_contexts: None,
            target_contexts: None,
            gbm_checksum: None,
            error,
        }
    }

    pub fn failure(case: &str, err: impl Into<String>) -> Self {
        Self {
            case: case.to_string(),
            ok: false,
            checksum: 0,
            timing: TimingStats::default(),
            gl_errors: 1,
            live_contexts: None,
            target_contexts: None,
            gbm_checksum: None,
            error: Some(err.into()),
        }
    }

    pub fn to_jsonl(&self) -> String {
        let mut out = format!(
            concat!(
                r#"{{"suite":"gfx","case":"{}","ok":{},"checksum":{},"#,
                r#""fps":{:.3},"p50_ms":{:.3},"p95_ms":{:.3},"p99_ms":{:.3},"max_ms":{:.3},"#,
                r#""gl_errors":{}"#,
            ),
            escape_json(&self.case),
            self.ok,
            self.checksum,
            self.timing.fps,
            self.timing.p50_ms,
            self.timing.p95_ms,
            self.timing.p99_ms,
            self.timing.max_ms,
            self.gl_errors,
        );
        if let Some(live) = self.live_contexts {
            out.push_str(&format!(r#","live_contexts":{live}"#));
        }
        if let Some(target) = self.target_contexts {
            out.push_str(&format!(r#","target_contexts":{target}"#));
        }
        if let Some(gbm) = self.gbm_checksum {
            out.push_str(&format!(r#","gbm_checksum":{gbm}"#));
        }
        if let Some(ref err) = self.error {
            out.push_str(&format!(r#","error":"{}""#, escape_json(err)));
        }
        out.push('}');
        out
    }
}

pub fn escape_json(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_and_percentiles_are_deterministic() {
        assert_eq!(fnv1a64(b"hello"), 0xa430_d846_80aa_bd0b);
        assert_eq!(
            fnv1a64_extend(fnv1a64_extend(FNV1A_INIT, b"hel"), b"lo"),
            fnv1a64(b"hello")
        );
        let samples = vec![1_000_000, 2_000_000, 3_000_000, 4_000_000, 20_000_000];
        let stats = TimingStats::from_samples_ns(&samples, 30_000_000);
        assert!((stats.p50_ms - 3.0).abs() < 1e-6);
        assert!((stats.max_ms - 20.0).abs() < 1e-6);
        assert!(stats.fps > 160.0 && stats.fps < 170.0);
    }

    #[test]
    fn jsonl_escapes_errors_and_emits_optional_fields() {
        let mut rec = BenchRecord::failure("context_capacity", "line1\n\"quoted\"");
        rec.live_contexts = Some(31);
        rec.target_contexts = Some(48);
        let line = rec.to_jsonl();
        assert!(line.starts_with(r#"{"suite":"gfx","case":"context_capacity","ok":false"#));
        assert!(line.contains(r#""live_contexts":31,"target_contexts":48"#));
        assert!(line.contains(r#""error":"line1\n\"quoted\"""#));
    }
}
