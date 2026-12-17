use cassist_engine::{
    graph::{processing_graph, Change, GraphError, NodeId, NodeKind, ProcessingSubmitError},
    processing::{Anchor, CompileError, Domain, Format, Input, Operation, Permission, Reuse, Spec},
};

const SOURCE: NodeId = NodeId(1);
const GAIN: NodeId = NodeId(2);
const TAP: NodeId = NodeId(3);
const PERMISSION: Permission = Permission(7);
const DOMAIN: Domain = Domain(5);
const INITIAL: [Change; 5] = [
    Change::Add(SOURCE, NodeKind::Source),
    Change::Add(GAIN, NodeKind::Transform),
    Change::Add(TAP, NodeKind::Output),
    Change::Connect(SOURCE, GAIN),
    Change::Connect(GAIN, TAP),
];

fn specs(gain: f32) -> [Spec<'static>; 3] {
    [
        Spec {
            node: SOURCE,
            permission: PERMISSION,
            operation: Operation::Source {
                format: Format {
                    rate: 48_000.try_into().unwrap(),
                    channels: 1,
                },
                anchor: Anchor {
                    epoch: 8,
                    programme_frame: 100,
                    content_frame: 50,
                },
            },
        },
        Spec {
            node: GAIN,
            permission: PERMISSION,
            operation: Operation::Gain {
                gain,
                map: &[0],
                reuse: Reuse::Stateless,
            },
        },
        Spec {
            node: TAP,
            permission: PERMISSION,
            operation: Operation::Output,
        },
    ]
}

#[test]
fn failures_leave_the_pending_pair_and_activation_switches_topology_and_pcm() {
    let (mut control, mut render) = processing_graph(DOMAIN, 4).unwrap();
    assert!(render.begin_block().sources().is_empty());
    assert_eq!(control.submit(0, &INITIAL, &specs(2.0)), Ok(1));
    assert_eq!(render.current().revision(), 0);

    let rewire = [Change::Remove(GAIN), Change::Connect(SOURCE, TAP)];
    assert_eq!(
        control.submit(1, &rewire, &specs(2.0)),
        Err(ProcessingSubmitError::Compile(CompileError::Unknown(GAIN)))
    );
    assert_eq!(
        control.submit(1, &[Change::Remove(GAIN)], &[]),
        Err(ProcessingSubmitError::Graph(GraphError::InvalidInputs(TAP)))
    );
    assert_eq!(control.revision(), 1);
    assert_eq!(control.latest().inputs(TAP), Some(&[GAIN][..]));

    let block = render.begin_block();
    assert_eq!(block.snapshot().revision(), 1);
    assert_eq!(block.snapshot().inputs(TAP), Some(&[GAIN][..]));
    let old = [Input {
        binding: block.sources()[0].binding,
        epoch: 8,
        start_frame: 50,
        samples: &[3.0, -2.0],
    }];
    let pcm = block.render(100, 2, &old).unwrap();
    assert_eq!(pcm.output(PERMISSION, TAP), Some(&[6.0, -4.0][..]));

    let [source, _, tap] = specs(2.0);
    assert_eq!(control.submit(1, &rewire, &[source, tap]), Ok(2));
    assert_eq!(render.current().revision(), 1);
    let block = render.begin_block();
    assert_eq!(block.snapshot().revision(), 2);
    assert_eq!(block.snapshot().inputs(TAP), Some(&[SOURCE][..]));
    assert_ne!(block.sources()[0].binding, old[0].binding);
    assert_eq!(block.stats().kernels, 0);
    let input = [Input {
        binding: block.sources()[0].binding,
        start_frame: 52,
        ..old[0]
    }];
    let pcm = block.render(102, 2, &input).unwrap();
    assert_eq!(pcm.output(PERMISSION, TAP), Some(&[3.0, -2.0][..]));
}

#[test]
fn obsolete_bindings_are_rejected_after_coalesced_descriptor_edits() {
    use cassist_engine::processing::RenderError;

    let (mut control, mut render) = processing_graph(DOMAIN, 1).unwrap();
    control.submit(0, &INITIAL, &specs(2.0)).unwrap();
    let first = render.begin_block().sources()[0].binding;
    control.submit(1, &[], &specs(4.0)).unwrap();
    assert_eq!(
        control.submit(1, &[], &[]),
        Err(ProcessingSubmitError::Graph(GraphError::Stale {
            expected: 1,
            actual: 2,
        }))
    );
    control.submit(2, &[], &specs(8.0)).unwrap();

    let block = render.begin_block();
    assert_eq!(block.snapshot().revision(), 3);
    assert_eq!(block.snapshot().created_revision(SOURCE), Some(1));
    let mut input = [Input {
        binding: first,
        epoch: 8,
        start_frame: 50,
        samples: &[3.0],
    }];
    assert!(matches!(
        block.render(100, 1, &input),
        Err(RenderError::SourceBinding(SOURCE))
    ));
    let block = render.begin_block();
    input[0].binding = block.sources()[0].binding;
    let pcm = block.render(100, 1, &input).unwrap();
    assert_eq!(pcm.output(PERMISSION, TAP), Some(&[24.0][..]));
}

#[test]
fn concurrent_writers_accept_only_one_pair_and_equal_revisions_do_not_match_bindings() {
    use cassist_engine::processing::RenderError;
    use std::{
        sync::{Arc, Barrier, Mutex},
        thread,
    };

    let (control, mut render) = processing_graph(DOMAIN, 1).unwrap();
    let control = Arc::new(Mutex::new(control));
    let barrier = Arc::new(Barrier::new(2));
    thread::scope(|scope| {
        let submit = |gain| {
            let revision = control.lock().unwrap().revision();
            barrier.wait();
            control
                .lock()
                .unwrap()
                .submit(revision, &INITIAL, &specs(gain))
        };
        let one = scope.spawn(move || submit(2.0));
        let two = scope.spawn(move || submit(4.0));
        let results = [one.join().unwrap(), two.join().unwrap()];
        assert_eq!(results.iter().filter(|&&r| r == Ok(1)).count(), 1);
        assert!(
            results.contains(&Err(ProcessingSubmitError::Graph(GraphError::Stale {
                expected: 0,
                actual: 1,
            })))
        );
    });

    let (mut other, mut other_render) = processing_graph(DOMAIN, 1).unwrap();
    other.submit(0, &INITIAL, &specs(2.0)).unwrap();
    let foreign = other_render.begin_block();
    let block = render.begin_block();
    assert_eq!(block.snapshot().revision(), foreign.snapshot().revision());
    let wrong = [Input {
        binding: foreign.sources()[0].binding,
        epoch: 8,
        start_frame: 50,
        samples: &[3.0],
    }];
    assert!(matches!(
        block.render(100, 1, &wrong),
        Err(RenderError::SourceBinding(SOURCE))
    ));
}

#[test]
fn live_pcm_borrow_survives_concurrent_descriptor_replacement() {
    use std::{sync::mpsc, thread};

    let (mut control, mut render) = processing_graph(DOMAIN, 1).unwrap();
    control.submit(0, &INITIAL, &specs(2.0)).unwrap();
    let (started, reading) = mpsc::channel();
    let (resume, continued) = mpsc::channel();
    thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let block = render.begin_block();
            let mut input = [Input {
                binding: block.sources()[0].binding,
                epoch: 8,
                start_frame: 50,
                samples: &[3.0],
            }];
            let pcm = block.render(100, 1, &input).unwrap();
            started.send(()).unwrap();
            continued.recv().unwrap();
            assert_eq!(pcm.output(PERMISSION, TAP), Some(&[6.0][..]));
            let block = render.begin_block();
            assert_eq!(block.snapshot().revision(), 2);
            input[0].binding = block.sources()[0].binding;
            input[0].start_frame = 51;
            let pcm = block.render(101, 1, &input).unwrap();
            assert_eq!(pcm.output(PERMISSION, TAP), Some(&[12.0][..]));
        });
        reading.recv().unwrap();
        control.submit(1, &[], &specs(4.0)).unwrap();
        control.collect_retired().unwrap();
        resume.send(()).unwrap();
        worker.join().unwrap();
    });
}
