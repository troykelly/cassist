use cassist_engine::graph::{graph, Change::*, NodeId, NodeKind::*};
use cassist_engine::processing::*;
use std::num::NonZeroU32;

const DOMAIN: Domain = Domain(4);
const SCOPE: Permission = Permission(7);
const SOURCE: NodeId = NodeId(1);

fn format(channels: u8) -> Format {
    Format {
        rate: NonZeroU32::new(48_000).unwrap(),
        channels,
    }
}

fn source(node: NodeId, permission: Permission, content_frame: u64) -> Spec<'static> {
    Spec {
        node,
        permission,
        operation: Operation::Source {
            format: format(2),
            anchor: Anchor {
                epoch: 12,
                programme_frame: 100,
                content_frame,
            },
        },
    }
}

fn gain(node: NodeId, gain: f32, map: &[u8], reuse: Reuse) -> Spec<'_> {
    Spec {
        node,
        permission: SCOPE,
        operation: Operation::Gain { gain, map, reuse },
    }
}

fn output(node: NodeId, permission: Permission) -> Spec<'static> {
    Spec {
        node,
        permission,
        operation: Operation::Output,
    }
}

fn input<'a>(plan: &Plan, source: usize, start: u64, samples: &'a [f32]) -> Input<'a> {
    Input {
        binding: plan.sources()[source].binding,
        epoch: 12,
        start_frame: start,
        samples,
    }
}

fn branches(transforms: &[Spec<'_>], max_frames: usize) -> Plan {
    let (mut control, _) = graph();
    let mut changes = vec![Add(SOURCE, Source)];
    let mut specs = vec![source(SOURCE, SCOPE, 500)];
    for &spec in transforms {
        let tap = NodeId(spec.node.0 + 1000);
        changes.extend([
            Add(spec.node, Transform),
            Connect(SOURCE, spec.node),
            Add(tap, Output),
            Connect(spec.node, tap),
        ]);
        specs.extend([spec, output(tap, SCOPE)]);
    }
    control.submit(0, &changes).unwrap();
    Plan::compile(control.latest(), DOMAIN, max_frames, &specs).unwrap()
}

#[test]
fn removing_and_restoring_taps_schedules_only_their_ancestors() {
    use cassist_engine::graph::{processing_graph, ProcessingSubmitError};

    let (mut control, mut render) = processing_graph(DOMAIN, 48).unwrap();
    let [isolated, a, b, mix, left, right, sum] = [2, 3, 4, 5, 6, 7, 8].map(NodeId);
    let mut changes = vec![Add(SOURCE, Source)];
    for node in [isolated, a, b] {
        changes.extend([Add(node, Transform), Connect(SOURCE, node)]);
    }
    changes.extend([Add(mix, Mix), Connect(isolated, mix), Connect(SOURCE, mix)]);
    for (from, tap) in [(a, left), (b, right), (mix, sum)] {
        changes.extend([Add(tap, Output), Connect(from, tap)]);
    }
    let specs = [
        source(SOURCE, SCOPE, 500),
        gain(isolated, 0.25, &[0, 1], Reuse::Isolated),
        gain(a, 0.5, &[0, 1], Reuse::Stateless),
        gain(b, 0.5, &[0, 1], Reuse::Stateless),
        Spec {
            node: mix,
            permission: SCOPE,
            operation: Operation::Mix {
                reuse: Reuse::Stateless,
            },
        },
        output(left, SCOPE),
        output(right, SCOPE),
        output(sum, SCOPE),
    ];
    let mut check = |revision, kernels, shared, summed: bool| {
        let block = render.begin_block();
        assert_eq!(block.snapshot().revision(), revision);
        assert_eq!(
            block.stats(),
            Stats {
                kernels,
                scratch_bytes: kernels * 48 * 2 * size_of::<f32>()
            }
        );
        assert_eq!(block.sources().len(), 1);
        let inputs = [Input {
            binding: block.sources()[0].binding,
            epoch: 12,
            start_frame: 500,
            samples: &[0.5; 96],
        }];
        let pcm = block.render(100, 48, &inputs).unwrap();
        if shared {
            let first = pcm.output(SCOPE, left).unwrap();
            assert_eq!(first, &[0.25; 96]);
            assert_eq!(first.as_ptr(), pcm.output(SCOPE, right).unwrap().as_ptr());
        } else {
            assert!(pcm.output(SCOPE, left).is_none());
            assert!(pcm.output(SCOPE, right).is_none());
        }
        assert_eq!(pcm.output(SCOPE, sum), summed.then_some(&[0.625; 96][..]));
    };
    assert_eq!(control.submit(0, &changes, &specs), Ok(1));
    check(1, 3, true, true);
    assert_eq!(control.submit(1, &[Remove(sum)], &specs[..7]), Ok(2));
    // Even dormant transforms and mixes must validate before publication.
    let mut invalid = specs;
    invalid[1] = gain(isolated, 1.0, &[2], Reuse::Isolated);
    assert_eq!(
        control.submit(2, &[], &invalid[..7]),
        Err(ProcessingSubmitError::Compile(CompileError::Descriptor(
            isolated
        )))
    );
    invalid[1] = gain(isolated, 1.0, &[0], Reuse::Isolated);
    assert_eq!(
        control.submit(2, &[], &invalid[..7]),
        Err(ProcessingSubmitError::Compile(CompileError::Format(mix)))
    );
    check(2, 1, true, false);
    assert_eq!(
        control.submit(2, &[Remove(left), Remove(right)], &specs[..5]),
        Ok(3)
    );
    check(3, 0, false, false);
    assert_eq!(
        control.submit(
            3,
            &[Add(sum, Output), Connect(mix, sum)],
            &[&specs[..5], &specs[7..]].concat()
        ),
        Ok(4)
    );
    check(4, 2, false, true);
}

#[test]
fn compatible_fanout_reuses_pcm_and_separates_map_format_parameter_and_state() {
    let continuity = Reuse::Continuity(1);
    let mut plan = branches(
        &[
            gain(NodeId(2), 0.5, &[0, 1], Reuse::Stateless),
            gain(NodeId(3), 0.5, &[0, 1], Reuse::Stateless),
            gain(NodeId(4), 0.5, &[1, 0], Reuse::Stateless),
            gain(NodeId(5), 0.5, &[0], Reuse::Stateless),
            gain(NodeId(6), 0.25, &[0, 1], Reuse::Stateless),
            gain(NodeId(7), 0.5, &[0, 1], continuity),
            gain(NodeId(8), 0.5, &[0, 1], continuity),
            gain(NodeId(9), 0.5, &[0, 1], Reuse::Continuity(2)),
            gain(NodeId(10), 0.5, &[0, 1], Reuse::Isolated),
            gain(NodeId(11), 0.5, &[0, 1], Reuse::Isolated),
        ],
        2,
    );
    assert_eq!(plan.stats().kernels, 8);
    assert_eq!(plan.stats().scratch_bytes, (7 * 4 + 2) * 4);
    let pcm = [0.25, 0.75, -0.5, 1.0];
    let inputs = [input(&plan, 0, 500, &pcm)];
    let block = plan.render(DOMAIN, 100, 2, &inputs).unwrap();
    let get = |id: u64| block.output(SCOPE, NodeId(id + 1000)).unwrap();
    assert_eq!(get(2), &[0.125, 0.375, -0.25, 0.5]);
    assert_eq!(get(4), &[0.375, 0.125, 0.5, -0.25]);
    assert_eq!(get(5), &[0.125, -0.25]);
    assert_eq!(get(6), &[0.0625, 0.1875, -0.125, 0.25]);
    assert!(std::ptr::eq(get(2), get(3)));
    assert!(std::ptr::eq(get(7), get(8)));
    for (a, b) in [(2, 4), (2, 5), (2, 6), (2, 7), (7, 9), (2, 10), (10, 11)] {
        assert_ne!(get(a).as_ptr(), get(b).as_ptr());
    }
    assert!(block.output(SCOPE, SOURCE).is_none());
    assert!(block.output(Permission(8), NodeId(1002)).is_none());
    assert_eq!(block.format(SCOPE, NodeId(1005)), Some(format(1)));
    let next = [input(&plan, 0, 502, &[0.5, 0.25])];
    let block = plan.render(DOMAIN, 102, 1, &next).unwrap();
    assert_eq!(block.output(SCOPE, NodeId(1002)).unwrap(), &[0.25, 0.125]);
}

#[test]
fn ordered_inputs_and_distinct_sources_survive_mix_and_tap_aliases() {
    let (mut control, _) = graph();
    let mut changes = Vec::new();
    let mut specs = Vec::new();
    for (id, frame) in [(1, 500), (2, 501), (3, 502)] {
        changes.push(Add(NodeId(id), Source));
        specs.push(source(NodeId(id), SCOPE, frame));
    }
    for (id, order) in [(4, [1, 2, 3]), (5, [1, 2, 3]), (6, [1, 3, 2])] {
        let mix = NodeId(id);
        let tap = NodeId(id + 6);
        changes.push(Add(mix, Mix));
        for i in order {
            changes.push(Connect(NodeId(i), mix));
        }
        changes.extend([Add(tap, Output), Connect(mix, tap)]);
        specs.extend([
            Spec {
                node: mix,
                permission: SCOPE,
                operation: Operation::Mix {
                    reuse: Reuse::Stateless,
                },
            },
            output(tap, SCOPE),
        ]);
    }
    // An output can feed another output without creating new work.
    changes.extend([Add(NodeId(13), Output), Connect(NodeId(10), NodeId(13))]);
    specs.push(output(NodeId(13), SCOPE));
    control.submit(0, &changes).unwrap();
    let mut plan = Plan::compile(control.latest(), DOMAIN, 1, &specs).unwrap();
    let inputs = [
        input(&plan, 0, 500, &[1.0, 0.0]),
        input(&plan, 1, 501, &[-1.0, 0.0]),
        input(&plan, 2, 502, &[f32::EPSILON / 4.0, 0.0]),
    ];
    assert_eq!(plan.stats().kernels, 2);
    // The first two mixes share work; the reordered third mix does not.
    assert_eq!(
        plan.block_work(1),
        Some(BlockWork {
            gain_kernels: 0,
            mix_kernels: 2,
            gain_multiplies: 0,
            mix_copied_samples: 4,
            mix_additions: 8,
            scratch_bytes: 4 * size_of::<f32>(),
        })
    );
    let block = plan.render(DOMAIN, 100, 1, &inputs).unwrap();
    let get = |id| block.output(SCOPE, NodeId(id)).unwrap();
    assert!(std::ptr::eq(get(10), get(11)));
    assert!(std::ptr::eq(get(10), get(13)));
    assert_eq!(get(10), &[f32::EPSILON / 4.0, 0.0]);
    assert_eq!(get(12), &[0.0, 0.0]);
}

#[test]
fn permission_domain_node_lifetime_and_position_fail_closed() {
    let (mut control, _) = graph();
    let tap = NodeId(2);
    control
        .submit(
            0,
            &[Add(SOURCE, Source), Add(tap, Output), Connect(SOURCE, tap)],
        )
        .unwrap();
    let specs = [source(SOURCE, SCOPE, 500), output(tap, SCOPE)];
    let denied = [specs[0], output(tap, Permission(8))];
    assert!(
        matches!(Plan::compile(control.latest(), DOMAIN, 1, &denied), Err(CompileError::Permission(tap_id)) if tap_id == tap)
    );
    let mut first = Plan::compile(control.latest(), DOMAIN, 1, &specs).unwrap();
    let pcm = [0.25, -0.5];
    let good = input(&first, 0, 500, &pcm);
    assert!(matches!(
        first.render(Domain(5), 100, 1, &[good]),
        Err(RenderError::Domain)
    ));
    assert!(matches!(
        first.render(DOMAIN, 101, 1, &[good]),
        Err(RenderError::SourcePosition(SOURCE))
    ));
    let wrong_epoch = Input { epoch: 13, ..good };
    assert!(matches!(
        first.render(DOMAIN, 100, 1, &[wrong_epoch]),
        Err(RenderError::SourcePosition(SOURCE))
    ));
    assert!(matches!(
        first.render(DOMAIN, 100, 2, &[good]),
        Err(RenderError::Block)
    ));
    assert!(matches!(
        first.render(DOMAIN, u64::MAX, 1, &[good]),
        Err(RenderError::Block)
    ));
    assert!(matches!(
        first.render(DOMAIN, 100, 1, &[]),
        Err(RenderError::SourceCount)
    ));
    let truncated = Input {
        samples: &pcm[..1],
        ..good
    };
    assert!(matches!(
        first.render(DOMAIN, 100, 1, &[truncated]),
        Err(RenderError::SourceLength(SOURCE))
    ));
    let inputs = [good];
    assert!(std::ptr::eq(
        first
            .render(DOMAIN, 100, 1, &inputs)
            .unwrap()
            .output(SCOPE, tap)
            .unwrap(),
        &pcm[..]
    ));
    control
        .submit(
            1,
            &[Remove(SOURCE), Add(SOURCE, Source), Connect(SOURCE, tap)],
        )
        .unwrap();
    let mut replacement = Plan::compile(control.latest(), DOMAIN, 1, &specs).unwrap();
    assert!(matches!(
        replacement.render(DOMAIN, 100, 1, &inputs),
        Err(RenderError::SourceBinding(SOURCE))
    ));
    let fresh = [input(&replacement, 0, 500, &pcm)];
    assert!(replacement.render(DOMAIN, 100, 1, &fresh).is_ok());
    let mut other = Plan::compile(control.latest(), Domain(5), 1, &specs).unwrap();
    assert!(matches!(
        other.render(Domain(5), 100, 1, &fresh),
        Err(RenderError::SourceBinding(SOURCE))
    ));
}

#[test]
fn descriptors_limits_and_incompatible_edges_are_rejected_off_render() {
    let (mut control, _) = graph();
    let transform = NodeId(2);
    control
        .submit(
            0,
            &[
                Add(SOURCE, Source),
                Add(transform, Transform),
                Connect(SOURCE, transform),
            ],
        )
        .unwrap();
    let original = source(SOURCE, SCOPE, 500);
    let valid = gain(transform, 1.0, &[0, 1], Reuse::Stateless);
    for frames in [0, MAX_BLOCK_FRAMES + 1, usize::MAX] {
        assert!(matches!(
            Plan::compile(control.latest(), DOMAIN, frames, &[original, valid]),
            Err(CompileError::BlockLimit)
        ));
    }
    assert!(
        matches!(Plan::compile(control.latest(), DOMAIN, 1, &[original]), Err(CompileError::Missing(id)) if id == transform)
    );
    assert!(matches!(
        Plan::compile(control.latest(), DOMAIN, 1, &[original, original]),
        Err(CompileError::Duplicate(SOURCE))
    ));
    assert!(
        matches!(Plan::compile(control.latest(), DOMAIN, 1, &[original, output(transform, SCOPE)]), Err(CompileError::Kind(transform_id)) if transform_id == transform)
    );
    for bad in [
        gain(transform, 1.0, &[], Reuse::Stateless),
        gain(transform, 1.0, &[2], Reuse::Stateless),
        gain(transform, 1.0, &[0; MAX_CHANNELS + 1], Reuse::Stateless),
        gain(transform, f32::NAN, &[0], Reuse::Stateless),
    ] {
        assert!(
            matches!(Plan::compile(control.latest(), DOMAIN, 1, &[original, bad]), Err(CompileError::Descriptor(id)) if id == transform)
        );
    }
}

#[test]
fn disjoint_permission_branches_and_incompatible_mix_formats() {
    let (mut control, _) = graph();
    let (a, b, tap_a, tap_b, mix) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5));
    control
        .submit(
            0,
            &[
                Add(a, Source),
                Add(b, Source),
                Add(tap_a, Output),
                Add(tap_b, Output),
                Connect(a, tap_a),
                Connect(b, tap_b),
            ],
        )
        .unwrap();
    let other = Permission(98);
    let mut specs = vec![
        source(a, SCOPE, 500),
        source(b, other, 500),
        output(tap_a, SCOPE),
        output(tap_b, other),
    ];
    let mut plan = Plan::compile(control.latest(), DOMAIN, 1, &specs).unwrap();
    let inputs = [
        input(&plan, 0, 500, &[0.5, 0.25]),
        input(&plan, 1, 500, &[0.25, 0.5]),
    ];
    assert!(matches!(
        plan.render(DOMAIN, 100, 1, &[inputs[1], inputs[0]]),
        Err(RenderError::SourceBinding(SOURCE))
    ));
    let block = plan.render(DOMAIN, 100, 1, &inputs).unwrap();
    assert_eq!(block.output(SCOPE, tap_a), Some(inputs[0].samples));
    assert_eq!(block.output(other, tap_b), Some(inputs[1].samples));
    assert!(block.output(SCOPE, tap_b).is_none());
    assert!(block.format(other, tap_a).is_none());

    control
        .submit(1, &[Add(mix, Mix), Connect(a, mix), Connect(b, mix)])
        .unwrap();
    specs.push(Spec {
        node: mix,
        permission: SCOPE,
        operation: Operation::Mix {
            reuse: Reuse::Stateless,
        },
    });
    assert!(
        matches!(Plan::compile(control.latest(), DOMAIN, 1, &specs), Err(CompileError::Permission(id)) if id == mix)
    );
    specs[1] = Spec {
        operation: Operation::Source {
            format: format(1),
            anchor: plan.sources()[1].anchor,
        },
        ..source(b, SCOPE, 500)
    };
    specs[3] = output(tap_b, SCOPE);
    assert!(
        matches!(Plan::compile(control.latest(), DOMAIN, 1, &specs), Err(CompileError::Format(id)) if id == mix)
    );
}

#[test]
fn separate_playback_positions_cannot_alias_even_with_matching_operations() {
    let (mut control, _) = graph();
    let [a, b, c, d, tap_a, tap_b] = [1, 2, 3, 4, 5, 6].map(NodeId);
    control
        .submit(
            0,
            &[
                Add(a, Source),
                Add(b, Source),
                Add(c, Transform),
                Add(d, Transform),
                Add(tap_a, Output),
                Add(tap_b, Output),
                Connect(a, c),
                Connect(b, d),
                Connect(c, tap_a),
                Connect(d, tap_b),
            ],
        )
        .unwrap();
    let specs = [
        source(a, SCOPE, 500),
        source(b, SCOPE, 900),
        gain(c, 0.5, &[0, 1], Reuse::Stateless),
        gain(d, 0.5, &[0, 1], Reuse::Stateless),
        output(tap_a, SCOPE),
        output(tap_b, SCOPE),
    ];
    let mut plan = Plan::compile(control.latest(), DOMAIN, 1, &specs).unwrap();
    let inputs = [
        input(&plan, 0, 500, &[0.5, 0.25]),
        input(&plan, 1, 900, &[0.25, 0.5]),
    ];
    assert_eq!(plan.stats().kernels, 2);
    let block = plan.render(DOMAIN, 100, 1, &inputs).unwrap();
    assert_eq!(block.output(SCOPE, tap_a).unwrap(), &[0.25, 0.125]);
    assert_eq!(block.output(SCOPE, tap_b).unwrap(), &[0.125, 0.25]);
    let stale = [
        inputs[0],
        Input {
            start_frame: 500,
            ..inputs[1]
        },
    ];
    assert!(
        matches!(plan.render(DOMAIN, 100, 1, &stale), Err(RenderError::SourcePosition(id)) if id == b)
    );
}

#[test]
fn max_graph_fanout_reserves_bounded_scratch_and_reuses_it_each_block() {
    const FANS: usize = (cassist_engine::graph::MAX_NODES - 1) / 2;
    let map = [0, 1, 0, 1, 0, 1, 0, 1];
    let bytes = MAX_BLOCK_FRAMES * MAX_CHANNELS * size_of::<f32>();
    for reuse in [Reuse::Stateless, Reuse::Isolated] {
        let specs: Vec<_> = (2..2 + FANS as u64)
            .map(|id| gain(NodeId(id), 0.5, &map, reuse))
            .collect();
        let mut plan = branches(&specs, MAX_BLOCK_FRAMES);
        let expected = if reuse == Reuse::Stateless { 1 } else { FANS };
        assert_eq!(
            plan.block_work(MAX_BLOCK_FRAMES),
            Some(BlockWork {
                gain_kernels: expected,
                mix_kernels: 0,
                gain_multiplies: expected * MAX_BLOCK_FRAMES * MAX_CHANNELS,
                mix_copied_samples: 0,
                mix_additions: 0,
                scratch_bytes: expected * bytes,
            })
        );
        assert_eq!(
            plan.stats(),
            Stats {
                kernels: expected,
                scratch_bytes: expected * bytes
            }
        );
        let pcm = [0.5; MAX_BLOCK_FRAMES * 2];
        let initial_slot = {
            let inputs = [input(&plan, 0, 500, &pcm)];
            let block = plan.render(DOMAIN, 100, MAX_BLOCK_FRAMES, &inputs).unwrap();
            block.output(SCOPE, NodeId(1002)).unwrap().as_ptr()
        };
        for index in 1..=16 {
            let offset = index * MAX_BLOCK_FRAMES as u64;
            let inputs = [input(&plan, 0, 500 + offset, &pcm)];
            let block = plan
                .render(DOMAIN, 100 + offset, MAX_BLOCK_FRAMES, &inputs)
                .unwrap();
            let first = block.output(SCOPE, NodeId(1002)).unwrap();
            let last = block.output(SCOPE, NodeId(1001 + FANS as u64)).unwrap();
            assert_eq!(first.as_ptr(), initial_slot);
            assert_eq!(first.len(), MAX_BLOCK_FRAMES * MAX_CHANNELS);
            assert_eq!(first, last);
            assert_eq!(std::ptr::eq(first, last), reuse == Reuse::Stateless);
        }
    }
}

#[test]
fn output_bus_edges_keep_identity_without_copying_pcm() {
    let (mut control, _) = graph();
    let (bus_a, bus_b) = (NodeId(2), NodeId(3));
    let mut changes = vec![
        Add(SOURCE, Source),
        Add(bus_a, Output),
        Add(bus_b, Output),
        Connect(SOURCE, bus_a),
        Connect(SOURCE, bus_b),
    ];
    let mut specs = vec![
        source(SOURCE, SCOPE, 500),
        output(bus_a, SCOPE),
        output(bus_b, SCOPE),
    ];
    for (id, upstream, reuse) in [
        (4, SOURCE, Reuse::Stateless),
        (5, bus_a, Reuse::Stateless),
        (6, bus_a, Reuse::Stateless),
        (7, bus_b, Reuse::Stateless),
        (8, bus_a, Reuse::Continuity(1)),
        (9, bus_a, Reuse::Continuity(2)),
        (10, bus_a, Reuse::Isolated),
        (11, bus_a, Reuse::Isolated),
        (12, NodeId(5), Reuse::Stateless),
        (13, NodeId(6), Reuse::Stateless),
    ] {
        let (node, tap) = (NodeId(id), NodeId(id + 100));
        changes.extend([
            Add(node, Transform),
            Connect(upstream, node),
            Add(tap, Output),
            Connect(node, tap),
        ]);
        specs.extend([gain(node, 0.5, &[0, 1], reuse), output(tap, SCOPE)]);
    }
    control.submit(0, &changes).unwrap();
    let mut plan = Plan::compile(control.latest(), DOMAIN, 1, &specs).unwrap();
    assert_eq!(plan.stats().kernels, 8);
    let pcm = [0.5, 0.25];
    let inputs = [input(&plan, 0, 500, &pcm)];
    let block = plan.render(DOMAIN, 100, 1, &inputs).unwrap();
    let read = |id| block.output(SCOPE, NodeId(id)).unwrap();
    assert!(std::ptr::eq(read(2), &pcm[..]));
    assert!(std::ptr::eq(read(3), &pcm[..]));
    assert!(std::ptr::eq(read(105), read(106)));
    assert!(std::ptr::eq(read(112), read(113)));
    for (a, b) in [(104, 105), (105, 107), (105, 108), (108, 109), (110, 111)] {
        assert_eq!(read(a), read(b));
        assert_ne!(read(a).as_ptr(), read(b).as_ptr());
    }
}

#[test]
fn chained_gain_and_mix_cover_every_frame_at_varying_block_lengths() {
    let (mut control, _) = graph();
    let [gain_a, gain_b, bus, mix, narrow, tap] = [2, 3, 4, 5, 6, 7].map(NodeId);
    control
        .submit(
            0,
            &[
                Add(SOURCE, Source),
                Add(gain_a, Transform),
                Add(gain_b, Transform),
                Add(bus, Output),
                Add(mix, Mix),
                Add(narrow, Transform),
                Add(tap, Output),
                Connect(SOURCE, gain_a),
                Connect(SOURCE, gain_b),
                Connect(gain_a, bus),
                Connect(bus, mix),
                Connect(gain_b, mix),
                Connect(mix, narrow),
                Connect(narrow, tap),
            ],
        )
        .unwrap();
    let specs = [
        source(SOURCE, SCOPE, 500),
        gain(gain_a, 0.5, &[1, 0, 1], Reuse::Stateless),
        gain(gain_b, 0.25, &[0, 1, 1], Reuse::Stateless),
        output(bus, SCOPE),
        Spec {
            node: mix,
            permission: SCOPE,
            operation: Operation::Mix {
                reuse: Reuse::Stateless,
            },
        },
        gain(narrow, 1.0, &[2, 1], Reuse::Stateless),
        output(tap, SCOPE),
    ];
    let mut plan = Plan::compile(control.latest(), DOMAIN, 4, &specs).unwrap();
    assert_eq!(plan.block_work(0), None);
    assert_eq!(plan.block_work(5), None);
    let mut offset = 0;
    for (frames, pcm, expected) in [
        (
            4,
            &[0.0, 1.0, 1.0, 0.0, -1.0, 0.5, 0.5, -1.0][..],
            &[0.75, 0.25, 0.0, 0.5, 0.375, -0.375, -0.75, 0.0][..],
        ),
        (1, &[0.5, 0.25][..], &[0.1875, 0.3125][..]),
        (
            3,
            &[-0.5, -0.5, 0.5, -0.5, 1.0, 0.5][..],
            &[-0.375, -0.375, -0.375, 0.125, 0.375, 0.625][..],
        ),
    ] {
        // Two three-channel gains, a two-input mix and a stereo gain.
        assert_eq!(
            plan.block_work(frames),
            Some(BlockWork {
                gain_kernels: 3,
                mix_kernels: 1,
                gain_multiplies: 8 * frames,
                mix_copied_samples: 3 * frames,
                mix_additions: 3 * frames,
                scratch_bytes: 11 * 4 * size_of::<f32>(),
            })
        );
        let inputs = [input(&plan, 0, 500 + offset, pcm)];
        let block = plan.render(DOMAIN, 100 + offset, frames, &inputs).unwrap();
        assert_eq!(block.output(SCOPE, bus).unwrap().len(), frames * 3);
        assert_eq!(block.output(SCOPE, tap).unwrap(), expected);
        offset += frames as u64;
    }
}

#[test]
#[ignore = "elapsed-time probe; run optimized and in isolation"]
fn processing_cost_probe() {
    use std::{hint::black_box, time::Instant};

    const FRAMES: usize = 256;
    const BLOCKS: u64 = 10_000;
    for fans in [1, 2, 32] {
        for reuse in [Reuse::Isolated, Reuse::Stateless] {
            let specs: Vec<_> = (2..2 + fans)
                .map(|id| gain(NodeId(id), 0.5, &[1, 0], reuse))
                .collect();
            let mut plan = branches(&specs, FRAMES);
            let pcm = [0.25; FRAMES * 2];
            let start = Instant::now();
            for block in 0..BLOCKS {
                let offset = block * FRAMES as u64;
                let inputs = [input(&plan, 0, 500 + offset, black_box(&pcm))];
                let result = plan.render(DOMAIN, 100 + offset, FRAMES, &inputs).unwrap();
                for tap in 1002..1002 + fans {
                    black_box(result.output(SCOPE, NodeId(tap)).unwrap());
                }
            }
            eprintln!(
                "fans={fans:2} mode={reuse:?} {:?} {:.1} ns/block",
                plan.stats(),
                start.elapsed().as_nanos() as f64 / BLOCKS as f64
            );
        }
    }
}
