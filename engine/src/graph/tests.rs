use super::*;
use std::sync::{mpsc, Barrier, Weak};
use std::thread;

fn id(n: u64) -> NodeId {
    NodeId(n)
}

fn initial() -> [Change; 7] {
    [
        Change::Add(id(1), NodeKind::Source),
        Change::Add(id(2), NodeKind::Output),
        Change::Add(id(3), NodeKind::Transform),
        Change::Add(id(4), NodeKind::Output),
        Change::Connect(id(1), id(2)),
        Change::Connect(id(2), id(3)),
        Change::Connect(id(3), id(4)),
    ]
}

#[test]
fn output_as_input_and_complete_boundary_visibility() {
    let (mut control, mut render) = graph();
    assert_eq!(control.submit(0, &initial()), Ok(1));
    assert_eq!(render.current().revision(), 0);
    assert!(render.current().order().is_empty());
    let current = render.begin_block();
    assert_eq!(current.revision(), 1);
    assert_eq!(current.order(), &[id(1), id(2), id(3), id(4)]);
    assert_eq!(current.inputs(id(3)), Some(&[id(2)][..]));
    assert_eq!(current.kind(id(2)), Some(NodeKind::Output));
    assert_eq!(render.begin_block().revision(), 1);
}

#[test]
fn cycles_against_pending_graph_are_rejected_without_mutation() {
    let (mut control, mut render) = graph();
    // All nodes are pending, not visible to the renderer yet.
    assert_eq!(control.submit(0, &initial()), Ok(1));
    assert_eq!(
        control.submit(1, &[Change::Connect(id(3), id(3))]),
        Err(GraphError::SelfLink(id(3)))
    );
    assert_eq!(
        control.submit(
            1,
            &[
                Change::Disconnect(id(1), id(2)),
                Change::Connect(id(4), id(2))
            ]
        ),
        Err(GraphError::Cycle)
    );
    assert_eq!(control.revision(), 1);
    assert_eq!(render.begin_block().inputs(id(2)), Some(&[id(1)][..]));
}

#[test]
fn concurrent_stale_edits_cannot_both_succeed() {
    let (control, mut render) = graph();
    let control = Arc::new(Mutex::new(control));
    let barrier = Arc::new(Barrier::new(2));
    let workers: Vec<_> = (1..=2)
        .map(|n| {
            let (control, barrier) = (Arc::clone(&control), Arc::clone(&barrier));
            thread::spawn(move || {
                let revision = control.lock().unwrap().revision();
                barrier.wait();
                control
                    .lock()
                    .unwrap()
                    .submit(revision, &[Change::Add(id(n), NodeKind::Source)])
            })
        })
        .collect();
    let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| **r == Ok(1)).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| **r
                == Err(GraphError::Stale {
                    expected: 0,
                    actual: 1
                }))
            .count(),
        1
    );
    assert_eq!(render.begin_block().order().len(), 1);
}

#[test]
fn invalid_transactions_and_limits_do_not_replace_pending_graph() {
    let (mut control, mut render) = graph();
    control.submit(0, &initial()).unwrap();
    assert_eq!(
        control.submit(1, &[Change::Connect(id(99), id(2))]),
        Err(GraphError::MissingNode(id(99)))
    );
    assert_eq!(
        control.submit(1, &[Change::Disconnect(id(1), id(2))]),
        Err(GraphError::InvalidInputs(id(2)))
    );
    assert_eq!(
        control.submit(1, &[Change::Connect(id(1), id(2))]),
        Err(GraphError::DuplicateEdge(id(1), id(2)))
    );
    let bulk: Vec<_> = (5..=MAX_NODES as u64 + 1)
        .map(|n| Change::Add(id(n), NodeKind::Source))
        .collect();
    assert_eq!(control.submit(1, &bulk), Err(GraphError::NodeLimit));
    assert_eq!(render.begin_block().revision(), 1);
    assert_eq!(render.current().order().len(), 4);
}

#[test]
fn later_pending_edit_preserves_prior_edits_and_input_order() {
    let (mut control, mut render) = graph();
    control.submit(0, &initial()).unwrap();
    control
        .submit(
            1,
            &[
                Change::Add(id(5), NodeKind::Mix),
                Change::Connect(id(4), id(5)),
                Change::Connect(id(1), id(5)),
                Change::Add(id(6), NodeKind::Output),
                Change::Connect(id(5), id(6)),
            ],
        )
        .unwrap();
    assert_eq!(render.current().revision(), 0);
    assert_eq!(render.begin_block().revision(), 2);
    assert_eq!(render.current().inputs(id(5)), Some(&[id(4), id(1)][..]));
}

#[test]
fn topology_busy_preserves_accepted_and_pending_revision_for_retry() {
    let (mut control, mut render) = graph();
    assert_eq!(control.submit(0, &initial()), Ok(1));
    let exchange = Arc::clone(&render.exchange);
    let held = exchange.lock().unwrap();
    assert_eq!(render.begin_block().revision(), 0);
    assert_eq!(
        control.submit(1, &[Change::Add(id(5), NodeKind::Source)]),
        Err(GraphError::Busy)
    );
    assert_eq!(control.revision(), 1);
    assert!(control.latest().kind(id(5)).is_none());
    assert!(Arc::ptr_eq(held.pending.as_ref().unwrap(), &control.latest));
    drop(held);
    assert_eq!(render.begin_block().revision(), 1);
    assert!(render.current().kind(id(5)).is_none());

    assert_eq!(
        control.submit(1, &[Change::Add(id(5), NodeKind::Source)]),
        Ok(2)
    );
    assert_eq!(control.revision(), 2);
    assert_eq!(render.current().revision(), 1);
    let active = render.begin_block();
    assert_eq!(active.revision(), 2);
    assert_eq!(active.order(), &[id(1), id(5), id(2), id(3), id(4)]);
}

fn poison_exchange<T: Send + 'static>(exchange: Arc<Mutex<Exchange<T>>>) {
    assert!(thread::spawn(move || {
        let _held = exchange.lock().unwrap();
        panic!("synthetic exchange poison");
    })
    .join()
    .is_err());
}

#[test]
fn topology_poison_preserves_accepted_pending_and_active_snapshots() {
    let (mut control, mut render) = graph();
    assert_eq!(control.submit(0, &initial()), Ok(1));
    assert_eq!(render.begin_block().revision(), 1);
    let active = Arc::clone(&render.current);
    assert_eq!(
        control.submit(1, &[Change::Add(id(5), NodeKind::Source)]),
        Ok(2)
    );
    let accepted = Arc::clone(&control.latest);
    let exchange = Arc::clone(&render.exchange);
    poison_exchange(Arc::clone(&exchange));

    assert_eq!(
        control.submit(2, &[Change::Remove(id(5))]),
        Err(GraphError::Poisoned)
    );
    assert_eq!(control.collect_retired(), Err(GraphError::Poisoned));
    assert_eq!(control.revision(), 2);
    assert!(Arc::ptr_eq(&control.latest, &accepted));
    assert_eq!(render.begin_block().revision(), 1);
    assert!(Arc::ptr_eq(&render.current, &active));
    let held = exchange.lock().err().unwrap().into_inner();
    assert!(Arc::ptr_eq(held.pending.as_ref().unwrap(), &accepted));
}

#[test]
fn retired_snapshots_are_reclaimed_by_control_after_boundary() {
    let (mut control, mut render) = graph();
    let first: Weak<Snapshot> = Arc::downgrade(&render.current);
    control.submit(0, &initial()).unwrap();
    assert!(first.upgrade().is_some());
    // A control-side collection cannot reclaim the graph still in render use.
    control.collect_retired().unwrap();
    assert!(first.upgrade().is_some());
    render.begin_block();
    assert!(first.upgrade().is_some());
    control.collect_retired().unwrap();
    assert!(first.upgrade().is_none());
    let last = Arc::downgrade(&render.current);
    drop(render);
    assert!(last.upgrade().is_some());
    drop(control);
    assert!(last.upgrade().is_none());
}

#[test]
fn a_live_reader_keeps_one_complete_plan_across_a_concurrent_rewire() {
    let (mut control, mut render) = graph();
    control.submit(0, &initial()).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (finish_tx, finish_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let block = render.begin_block();
        assert_eq!(block.inputs(id(4)), Some(&[id(3)][..]));
        started_tx.send(()).unwrap();
        finish_rx.recv().unwrap();
        assert_eq!(block.revision(), 1);
        assert_eq!(block.created_revision(id(2)), Some(1));
        assert_eq!(block.inputs(id(4)), Some(&[id(3)][..]));
        let next = render.begin_block();
        assert_eq!(next.revision(), 2);
        assert_eq!(next.created_revision(id(2)), Some(2));
        assert_eq!(next.inputs(id(4)), Some(&[id(2)][..]));
        render
    });
    started_rx.recv().unwrap();
    control
        .submit(
            1,
            &[
                Change::Remove(id(3)),
                Change::Remove(id(2)),
                Change::Add(id(2), NodeKind::Output),
                Change::Connect(id(1), id(2)),
                Change::Connect(id(2), id(4)),
            ],
        )
        .unwrap();
    finish_tx.send(()).unwrap();
    let render = worker.join().unwrap();
    assert_eq!(render.current().order(), &[id(1), id(2), id(4)]);
}

#[test]
fn dense_fanout_enforces_edge_and_transaction_limits() {
    let (mut control, mut render) = graph();
    let mut edits = Vec::new();
    for n in 0..32 {
        edits.push(Change::Add(id(n), NodeKind::Source));
    }
    for n in 32..48 {
        edits.push(Change::Add(id(n), NodeKind::Mix));
        for s in 0..32 {
            edits.push(Change::Connect(id(s), id(n)));
        }
    }
    assert_eq!(control.submit(0, &edits), Ok(1));
    assert_eq!(control.latest().edges, MAX_EDGES);
    assert_eq!(
        control.submit(
            1,
            &[
                Change::Add(id(48), NodeKind::Output),
                Change::Connect(id(32), id(48))
            ]
        ),
        Err(GraphError::EdgeLimit)
    );
    assert_eq!(
        control.submit(1, &vec![Change::Remove(id(0)); MAX_CHANGES + 1]),
        Err(GraphError::ChangeLimit)
    );
    assert_eq!(
        render.begin_block().order(),
        &(0..48).map(id).collect::<Vec<_>>()
    );
    assert_eq!(control.submit(1, &[Change::Remove(id(0))]), Ok(2));
    assert_eq!(render.begin_block().inputs(id(32)).unwrap().len(), 31);
    assert_eq!(control.latest().edges, MAX_EDGES - 16);
}

#[test]
fn repeated_topology_changes_coalesce_and_release_old_plans() {
    let (mut control, mut render) = graph();
    control.submit(0, &initial()).unwrap();
    render.begin_block();
    for _ in 0..1_000 {
        let before = Arc::downgrade(&render.current);
        let revision = control.revision();
        control
            .submit(
                revision,
                &[
                    Change::Add(id(9), NodeKind::Output),
                    Change::Connect(id(2), id(9)),
                ],
            )
            .unwrap();
        let skipped = Arc::downgrade(&control.latest);
        control
            .submit(revision + 1, &[Change::Remove(id(9))])
            .unwrap();
        assert!(skipped.upgrade().is_none());
        assert_eq!(render.begin_block().revision(), revision + 2);
        assert!(render.current().kind(id(9)).is_none());
        assert!(before.upgrade().is_some());
        control.collect_retired().unwrap();
        assert!(before.upgrade().is_none());
    }
}

fn pcm_spec() -> [Spec<'static>; 1] {
    use crate::processing::{Anchor, Format, Operation, Permission};

    [Spec {
        node: id(1),
        permission: Permission(2),
        operation: Operation::Source {
            format: Format {
                rate: 48_000.try_into().unwrap(),
                channels: 1,
            },
            anchor: Anchor {
                epoch: 0,
                programme_frame: 0,
                content_frame: 0,
            },
        },
    }]
}

#[test]
fn processing_busy_and_poison_preserve_accepted_and_pending_pairs() {
    use crate::processing::{Anchor, Operation};

    let (mut control, mut render) = processing_graph(Domain(1), 1).unwrap();
    let exchange = Arc::clone(&render.exchange);
    let [source] = pcm_spec();
    assert_eq!(
        control.submit(0, &[Change::Add(id(1), NodeKind::Source)], &[source]),
        Ok(1)
    );
    let Operation::Source { format, anchor } = source.operation else {
        unreachable!()
    };
    let added = Spec {
        node: id(3),
        operation: Operation::Source {
            format,
            anchor: Anchor { epoch: 7, ..anchor },
        },
        ..source
    };
    let changes = [Change::Add(id(3), NodeKind::Source)];
    let specs = [source, added];
    let held = exchange.lock().unwrap();
    let initial_binding = held.pending.as_ref().unwrap().plan.sources()[0].binding;
    let block = render.begin_block();
    assert_eq!(block.snapshot().revision(), 0);
    assert!(block.sources().is_empty());
    assert_eq!(
        control.submit(1, &changes, &specs),
        Err(ProcessingSubmitError::Graph(GraphError::Busy))
    );
    assert_eq!(control.revision(), 1);
    assert!(control.latest().kind(id(3)).is_none());
    let pending = held.pending.as_ref().unwrap();
    assert!(Arc::ptr_eq(&pending.snapshot, &control.latest));
    assert_eq!(pending.plan.sources()[0].binding, initial_binding);
    drop(held);

    let block = render.begin_block();
    assert_eq!(block.snapshot().revision(), 1);
    assert_eq!(block.sources()[0].binding, initial_binding);
    assert_eq!(control.submit(1, &changes, &specs), Ok(2));
    assert_eq!(control.revision(), 2);
    assert_eq!(render.current().revision(), 1);
    let block = render.begin_block();
    assert_eq!(block.snapshot().revision(), 2);
    assert_eq!(block.snapshot().order(), &[id(1), id(3)]);
    assert_eq!(block.sources().len(), 2);
    let active = block.sources()[0].binding;
    assert_ne!(active, initial_binding);
    assert_eq!(block.sources()[1].node, id(3));
    assert_eq!(block.sources()[1].anchor.epoch, 7);

    assert_eq!(
        control.submit(2, &[Change::Remove(id(3))], &[source]),
        Ok(3)
    );
    let pending_binding = exchange
        .lock()
        .unwrap()
        .pending
        .as_ref()
        .unwrap()
        .plan
        .sources()[0]
        .binding;
    poison_exchange(Arc::clone(&exchange));
    let block = render.begin_block();
    assert_eq!(block.snapshot().revision(), 2);
    assert_eq!(block.snapshot().order(), &[id(1), id(3)]);
    assert_eq!(block.sources()[0].binding, active);
    assert_eq!(control.collect_retired(), Err(GraphError::Poisoned));
    assert_eq!(
        control.submit(3, &[Change::Remove(id(1))], &[]),
        Err(ProcessingSubmitError::Graph(GraphError::Poisoned))
    );
    assert_eq!(control.revision(), 3);
    assert_eq!(control.latest().order(), &[id(1)]);
    // Inspect the poisoned slot in this test; production must not recover it.
    let held = exchange.lock().err().unwrap().into_inner();
    let pending = held.pending.as_ref().unwrap();
    assert!(Arc::ptr_eq(&pending.snapshot, &control.latest));
    assert_eq!(pending.plan.revision(), 3);
    assert_eq!(pending.plan.sources()[0].binding, pending_binding);
}

#[test]
fn processing_bundles_coalesce_and_retire_off_render() {
    let (mut control, mut render) = processing_graph(Domain(1), 1).unwrap();
    control
        .submit(0, &[Change::Add(id(1), NodeKind::Source)], &pcm_spec())
        .unwrap();
    render.begin_block();
    for _ in 0..1_000 {
        let old_snapshot = Arc::downgrade(&render.current.snapshot);
        let old_binding = render.current.plan.sources()[0].binding;
        let revision = control.revision();
        control.submit(revision, &[], &pcm_spec()).unwrap();
        let skipped = Arc::downgrade(&control.latest);
        control.submit(revision + 1, &[], &pcm_spec()).unwrap();
        assert!(skipped.upgrade().is_none());
        let block = render.begin_block();
        assert_eq!(block.snapshot().revision(), revision + 2);
        assert_ne!(block.sources()[0].binding, old_binding);
        let exchange = render.exchange.lock().unwrap();
        let retired = exchange.retired.as_ref().unwrap();
        assert!(old_snapshot.ptr_eq(&Arc::downgrade(&retired.snapshot)));
        assert_eq!(retired.plan.sources()[0].binding, old_binding);
        drop(exchange);
        control.collect_retired().unwrap();
        assert!(old_snapshot.upgrade().is_none());
    }
}

#[test]
#[ignore = "timing probe; run optimized and without other tests"]
fn boundary_cost_probe() {
    use std::{hint::black_box, time::Instant};
    const N: u32 = 5_000_000;
    let (mut control, mut render) = graph();
    control.submit(0, &initial()).unwrap();
    render.begin_block();
    control.collect_retired().unwrap();
    for _ in 0..3 {
        let start = Instant::now();
        for _ in 0..N {
            black_box(black_box(&render).current());
        }
        let baseline = start.elapsed().as_secs_f64() * 1e9 / f64::from(N);
        let start = Instant::now();
        for _ in 0..N {
            black_box(black_box(&mut render).begin_block());
        }
        let check = start.elapsed().as_secs_f64() * 1e9 / f64::from(N);
        println!("per block ns: baseline={baseline:.2} unchanged={check:.2}");
    }
}

#[test]
#[ignore = "timing probe; run optimized and without other tests"]
fn processing_boundary_cost_probe() {
    use std::{hint::black_box, time::Instant};

    const N: u32 = 5_000_000;
    const SWAPS: u32 = 100_000;
    let (mut control, mut render) = processing_graph(Domain(1), 1).unwrap();
    control
        .submit(0, &[Change::Add(id(1), NodeKind::Source)], &pcm_spec())
        .unwrap();
    render.begin_block();
    control.collect_retired().unwrap();
    for _ in 0..3 {
        let start = Instant::now();
        for _ in 0..N {
            black_box(black_box(&mut render).begin_block());
        }
        let steady = start.elapsed().as_secs_f64() * 1e9 / f64::from(N);
        let start = Instant::now();
        for _ in 0..SWAPS {
            control
                .submit(control.revision(), &[], &pcm_spec())
                .unwrap();
            black_box(black_box(&mut render).begin_block());
            control.collect_retired().unwrap();
        }
        let swap = start.elapsed().as_secs_f64() * 1e9 / f64::from(SWAPS);
        println!("ns per idle boundary={steady:.2}, compile/publish/activate/collect={swap:.2}");
    }
}
