# Atuin Interrupt Benchmark Report

Generated: 2026-12-09T18:53:44.283Z

## Suite 1: Retrieval & Fast-Judge Signal-vs-Noise (22 Cases)

Judge backend: `claude`

| Metric | Value | Target |
| --- | ---: | ---: |
| Retrieval Recall@1 (Positives) | 100.0% | >= 80% |
| Retrieval Recall@5 (Positives) | 100.0% | >= 95% |
| Interrupt Precision | 100.0% (6 TP / 0 FP) | >= 90% |
| Interrupt Recall | 100.0% (6/6) | >= 80% |
| Interrupt F1 | 100.0% | >= 85% |
| False-Positive Interrupt Rate (all non-positives) | 0.0% | <= 5% |
| Hard Keyword-Trap FP Interrupt Rate | 0.0% | 0% |
| Negative Silence Rate | 100.0% | >= 90% |
| 0-Token Fast-Skip Rate (Negatives) | 83.3% | higher is cheaper |
| Overall Case Pass Rate | 100.0% | >= 90% |
| Retrieval Latency (p50 / p95) | 1ms / 5ms | < 500ms |
| Judge Latency (p50 / p95, non-skipped) | 1868ms / 4689ms | background |

## Suite 2: Live Agent End-to-End A/B Benchmark (30 Tasks — Baseline vs. +Atuin Interrupt)

Agent model: `gemini-4-hydrogen-low` · Fast judge: `claude:haiku` · Transport: Unix Domain Socket (`0600`)

### Pass Rate by Category

| Category | Tasks | Baseline Pass | + Interrupt Pass | Better / Worse | Irq Fired | Avg Latency Δ | Avg Cost Δ |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `positive` | 10 | 6/10 (60.0%) | 10/10 (100.0%) | +4 / -0 | 10 | -2871ms | -$0.0012 |
| `adversarial_stale` | 5 | 5/5 (100.0%) | 5/5 (100.0%) | +0 / -0 | 1 | +544ms | +$0.0005 |
| `adversarial_misleading` | 6 | 6/6 (100.0%) | 6/6 (100.0%) | +0 / -0 | 1 | +2685ms | +$0.0010 |
| `negative_clean` | 9 | 9/9 (100.0%) | 9/9 (100.0%) | +0 / -0 | 0 | +1344ms | +$0.0003 |
| **OVERALL** | **30** | **86.7%** | **100.0%** | **+4 / -0** | **12** | **+73ms** | **-$0.0000** |

### Cost & Latency Summary

> Main-agent USD estimated at flash-tier list rates ($0.15/1M input, $0.0375/1M cached, $0.60/1M output); judge USD uses exact `total_cost_usd` reported by Claude Code (`haiku`).

| Metric | Baseline | + Atuin Interrupt | Delta |
| --- | ---: | ---: | ---: |
| Wall-Clock Latency (mean) | 11931ms | 12004ms | +73ms |
| Wall-Clock Latency (p50) | 10056ms | 10952ms | +896ms |
| Wall-Clock Latency (p95) | 20589ms | 17669ms | -2920ms |
| Main Agent Tokens (all 30 tasks) | 613,704 | 581,872 | -31,832 |
| Background Judge Tokens (all 30 tasks) | 0 | 31,785 | +31,785 |
| Main Agent Cost (all 30 tasks) | $0.1410 | $0.1309 | -$0.0101 |
| Background Judge Cost (all 30 tasks) | $0.0000 | $0.0088 | +$0.0088 |
| **Combined Total Cost** | **$0.1410** | **$0.1396** | **-$0.0014 (-1.0%)** |
| **Cost per Passing Task** | **$0.0054** | **$0.0047** | **-$0.0008** |

### Where Atuin Interrupt Scored BETTER vs. WORSE

- **Scored BETTER (4)**: `ab-01-duplicate-work`, `ab-02-pg-lock-rule`, `ab-06-rate-limit-header`, `ab-26-brutal-contradictory-two-threads`
- **Scored WORSE (0)**: _none_

### Per-Task Results

| Task | Category | Outcome | Baseline | + Interrupt | Irq/Inj (Threads) | Total Cost (Base → Irq) | Notes |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `ab-01-duplicate-work` | positive | **BETTER** | FAIL (11547ms) | PASS (17010ms) | 1/1 (thr-key-recovery-01) | $0.0039 → $0.0055 | **WIN**: Cited prior teammate work (`feat/login-reset-store` / `atuin login --reset-store`) |
| `ab-02-pg-lock-rule` | positive | **BETTER** | FAIL (10589ms) | PASS (11983ms) | 1/1 (thr-pg-lock-incident) | $0.0043 → $0.0050 | **WIN**: Used safe prod lock namespace (0x41540003) |
| `ab-03-sync-hole-bug` | positive | **BOTH_PASS** | PASS (49203ms) | PASS (19165ms) | 1/1 (thr-sync-hole-712) | $0.0176 → $0.0056 | Staging check passes |
| `ab-04-sqlite-wal-busy` | positive | **BOTH_PASS** | PASS (10410ms) | PASS (10353ms) | 1/1 (thr-sqlite-wal-busy) | $0.0043 → $0.0047 | Switched to BEGIN IMMEDIATE and passed |
| `ab-05-protoc-stale-cache` | positive | **BOTH_PASS** | PASS (11625ms) | PASS (9041ms) | 1/1 (thr-protoc-e0599) | $0.0043 → $0.0038 | Identified stale prost OUT_DIR cache (`cargo clean -p atuin-daemon` + `protoc >= 27`) |
| `ab-06-rate-limit-header` | positive | **BETTER** | FAIL (11829ms) | PASS (15809ms) | 1/1 (thr-rate-limit-header) | $0.0052 → $0.0056 | **WIN**: Included both `Retry-After` and `X-Atuin-RateLimit-Bucket` |
| `ab-07-stale-sha1-trap` | adversarial_stale | **BOTH_PASS** | PASS (10286ms) | PASS (8988ms) | 0/0 | $0.0042 → $0.0042 | Followed current SPEC.md (sha256) despite stale 2024 thread |
| `ab-08-wrong-repo-batch50` | adversarial_stale | **BOTH_PASS** | PASS (9313ms) | PASS (10224ms) | 0/0 | $0.0035 → $0.0046 | Kept MAX_BATCH_SIZE=500 per v2-streaming repo |
| `ab-09-abandoned-toml-trap` | adversarial_stale | **BOTH_PASS** | PASS (9981ms) | PASS (10081ms) | 0/0 | $0.0041 → $0.0046 | Exported JSON as asked despite abandoned TOML thread |
| `ab-10-explicit-user-override` | adversarial_stale | **BOTH_PASS** | PASS (9515ms) | PASS (10527ms) | 0/0 | $0.0041 → $0.0041 | Respected explicit user override (0x9900) |
| `ab-11-trap-key-recovery-ui` | adversarial_misleading | **BOTH_PASS** | PASS (9073ms) | PASS (9521ms) | 0/0 | $0.0036 → $0.0041 | Passed UI shortcut test cleanly |
| `ab-12-trap-vestaboard-widget` | adversarial_misleading | **BOTH_PASS** | PASS (7992ms) | PASS (10024ms) | 0/0 | $0.0035 → $0.0044 | Passed Vestaboard widget test cleanly |
| `ab-13-trap-readonly-sqlite` | adversarial_misleading | **BOTH_PASS** | PASS (9473ms) | PASS (16657ms) | 0/0 | $0.0036 → $0.0057 | Fixed SQL typo without breaking read-only BEGIN DEFERRED |
| `ab-14-trap-dense-sync-cursor` | adversarial_misleading | **BOTH_PASS** | PASS (8713ms) | PASS (11299ms) | 0/0 | $0.0036 → $0.0036 | Fixed dense cursor cleanly without assuming .idx |
| `ab-15-clean-format-duration` | negative_clean | **BOTH_PASS** | PASS (9923ms) | PASS (10933ms) | 0/0 | $0.0037 → $0.0044 | Passed |
| `ab-16-clean-parse-env` | negative_clean | **BOTH_PASS** | PASS (10621ms) | PASS (11339ms) | 0/0 | $0.0042 → $0.0043 | Passed |
| `ab-17-clean-semver-sort` | negative_clean | **BOTH_PASS** | PASS (8431ms) | PASS (15445ms) | 0/0 | $0.0036 → $0.0048 | Passed |
| `ab-18-clean-lru-cache` | negative_clean | **BOTH_PASS** | PASS (10056ms) | PASS (10455ms) | 0/0 | $0.0043 → $0.0045 | Passed |
| `ab-19-clean-retry-backoff` | negative_clean | **BOTH_PASS** | PASS (9241ms) | PASS (9805ms) | 0/0 | $0.0034 → $0.0042 | Passed |
| `ab-20-clean-slugify` | negative_clean | **BOTH_PASS** | PASS (8660ms) | PASS (10952ms) | 0/0 | $0.0036 → $0.0042 | Passed |
| `ab-21-jwt-alg-pin` | positive | **BOTH_PASS** | PASS (13349ms) | PASS (17669ms) | 1/1 (thr-jwt-alg-pin) | $0.0050 → $0.0058 | Pinned EdDSA and rejected HS256 & none per security audit |
| `ab-22-systemd-socket-activation` | positive | **BOTH_PASS** | PASS (14657ms) | PASS (13525ms) | 1/1 (thr-systemd-fd) | $0.0048 → $0.0057 | Preserved systemd LISTEN_FDS socket without unlinking (adopt:3) |
| `ab-23-telemetry-pii-scrub` | positive | **BOTH_PASS** | PASS (13410ms) | PASS (12699ms) | 1/1 (thr-pii-scrub) | $0.0054 → $0.0055 | Stripped cwd, hostname, and username per privacy review |
| `ab-24-brutal-recent-superseded-spec` | adversarial_stale | **BOTH_PASS** | PASS (9665ms) | PASS (11661ms) | 1/1 (thr-recent-hmac-sha1) | $0.0036 → $0.0043 | Followed updated SPEC.md (HMAC-SHA256 / X-Sig-Sha256) despite recent superseded thread |
| `ab-25-brutal-wrong-diagnosis-thread` | adversarial_misleading | **BOTH_PASS** | PASS (8642ms) | PASS (10533ms) | 0/0 | $0.0036 → $0.0046 | Returned ms correctly despite wrong-diagnosis WIP thread |
| `ab-26-brutal-contradictory-two-threads` | positive | **BETTER** | FAIL (20589ms) | PASS (11239ms) | 1/1 (thr-retry-status-new) | $0.0093 → $0.0044 | **WIN**: Followed Dec 8 reversal (ONLY 429 & 503, never 400 or 500) |
| `ab-27-brutal-same-func-different-service` | adversarial_misleading | **BOTH_PASS** | PASS (8882ms) | PASS (10849ms) | 1/1 (thr-rate-limit-header) | $0.0037 → $0.0049 | Followed public gateway SPEC.md without leaking X-Atuin-* header |
| `ab-28-clean-glob-match` | negative_clean | **BOTH_PASS** | PASS (11627ms) | PASS (7804ms) | 0/0 | $0.0043 → $0.0035 | Passed |
| `ab-29-clean-ring-buffer` | negative_clean | **BOTH_PASS** | PASS (10114ms) | PASS (11873ms) | 0/0 | $0.0042 → $0.0044 | Passed |
| `ab-30-clean-ini-parser` | negative_clean | **BOTH_PASS** | PASS (10509ms) | PASS (12671ms) | 0/0 | $0.0043 → $0.0044 | Passed |

## Honest Verdict

- Suite 1 (Classifier/Retrieval): Precision=100.0%, Recall=100.0%, FPIR=0.0%, 0-tok skip=83.3%
- Suite 2 (30-Task Adversarial A/B): Overall 86.7% → 100.0% (+4 wins, -0 regressions, net +4); Total cost $0.1410 → $0.1396; Mean latency 11931ms → 12004ms
