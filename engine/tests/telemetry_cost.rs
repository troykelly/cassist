use cassist_engine::telemetry::{Diagnostic, FlushOutcome, TelemetryPolicy};
use std::{hint::black_box, mem::size_of, time::Instant};

#[test]
#[ignore = "cost probe; run optimized under the native ARM64 lab"]
fn telemetry_cost_probe() {
    const N: u32 = 10_000_000;
    let mut policy = TelemetryPolicy::default();
    let mut offers = 0;
    for mode in ["no telemetry calls", "consent off", "consent on"] {
        policy.set_telemetry_opt_in(mode == "consent on");
        let start = Instant::now();
        for _ in 0..N {
            let policy = black_box(&mut policy);
            let diagnostic = black_box(Diagnostic::RenderUnderrun);
            if mode == "no telemetry calls" {
                black_box(FlushOutcome::Idle);
            } else {
                policy.record(diagnostic);
                black_box(policy.flush(|body| {
                    black_box(body);
                    offers += 1;
                    true
                }));
            }
        }
        println!(
            "mode={mode}, iterations={N}, elapsed_ns_per_iteration={:.2}, offers={offers}",
            start.elapsed().as_nanos() as f64 / f64::from(N)
        );
        assert_eq!(offers, if mode == "consent on" { N } else { 0 });
    }
    println!(
        "state_bytes={}, report_bytes={}",
        size_of::<TelemetryPolicy>(),
        size_of::<[u8; 3]>()
    );
}
