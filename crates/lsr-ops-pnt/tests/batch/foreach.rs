//! For-Each blocks: Begin → body → End, End wired back into Begin's `end`.

use lsr_core::graph::{Edit, Endpoint, Network, Node, NodeId, Param, Wire};
use lsr_core::pack::{PackDef, PackInput, PackOutput, PackSet, ParamTarget, PromotedParam};
use lsr_core::registry::Registry;
use serde_json::{Value, json};

use crate::*;

/// `source` → For-Each (`params`) → body → End → back into `end`; the body
/// is Attribute Math adding `iteration` to `P` (so pass k moves by k on X).
fn block(b: &mut Build<'_>, source: NodeId, params: &[(&str, Value)]) -> (NodeId, NodeId) {
    let begin = b.after(source, "pnt.foreach", params);
    let shift = b.after(
        begin,
        "pnt.attribute_math",
        &[
            ("a", json!("P")),
            ("operation", json!("add")),
            ("b_from", json!("attribute")),
            ("b", json!("iteration")),
        ],
    );
    let end = b.after(shift, "pnt.foreach_end", &[]);
    b.wire(end, begin, "end");
    (begin, end)
}

#[test]
fn foreach_count_runs_the_body_per_pass_and_merges() {
    let _g = serial();
    let Some(mut e) = engine(8) else { return };
    let mut b = Build::new(&mut e);
    let grid = grid4(&mut b);
    let (_, end) = block(&mut b, grid, &[("iterations", json!(3))]);
    b.done();
    for f in 0..3 {
        // The same every frame: the passes start over.
        cook(&mut e, &[end], f);
        assert_eq!(count(&e, end), 12);
        let mut want = Vec::new();
        for k in 0..3 {
            let x = k as f32;
            want.extend([
                [-1.0 + x, -1.0, 0.0],
                [1.0 + x, -1.0, 0.0],
                [-1.0 + x, 1.0, 0.0],
                [1.0 + x, 1.0, 0.0],
            ]);
        }
        assert_rows(&floats(&e, end, "P"), &want, 1e-6);
        assert_eq!(
            words(&e, end, "iteration"),
            [0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2]
        );
        assert_eq!(words(&e, end, "id"), [0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3]);
    }
    assert!(!e.geometry(end).unwrap().is_gpu_counted());
}

#[test]
fn foreach_pieces_gives_pass_k_piece_k() {
    let _g = serial();
    let Some(mut e) = engine(8) else { return };
    let mut b = Build::new(&mut e);
    let grid = grid4(&mut b);
    // Pieces of two points: {0, 1} and {2, 3}; a third pass finds none.
    let pieces = b.after(grid, "pnt.piece", &[("size", json!(2))]);
    let (_, end) = block(
        &mut b,
        pieces,
        &[("mode", json!("pieces")), ("iterations", json!(3))],
    );
    b.done();
    for f in 0..2 {
        cook(&mut e, &[end], f);
        assert_eq!(count(&e, end), 4);
        assert_eq!(words(&e, end, "id"), [0, 1, 2, 3]);
        assert_eq!(words(&e, end, "iteration"), [0, 0, 1, 1]);
        assert_rows(
            &floats(&e, end, "P"),
            &[
                [-1.0, -1.0, 0.0],
                [1.0, -1.0, 0.0],
                [0.0, 1.0, 0.0],
                [2.0, 1.0, 0.0],
            ],
            1e-6,
        );
    }
    assert!(e.geometry(end).unwrap().is_gpu_counted());
}

/// Only pieces 0 to Iterations − 1 are passed; a bad piece attribute is a
/// node error.
#[test]
fn foreach_pieces_are_bounded_and_checked() {
    let _g = serial();
    let Some(mut e) = engine(8) else { return };
    let mut b = Build::new(&mut e);
    let grid = grid4(&mut b);
    let pieces = b.after(grid, "pnt.piece", &[("size", json!(1))]);
    let (_, end) = block(
        &mut b,
        pieces,
        &[("mode", json!("pieces")), ("iterations", json!(2))],
    );
    let (bad, _) = block(
        &mut b,
        grid,
        &[("mode", json!("pieces")), ("attribute", json!("P"))],
    );
    b.done();
    cook(&mut e, &[end], 0);
    assert_eq!(words(&e, end, "id"), [0, 1]);
    e.set_frame(1);
    e.cook(&[bad], 0.0).unwrap();
    assert!(e.error(bad).unwrap().contains("one component"));
}

#[test]
fn foreach_end_outside_a_block_passes_its_input() {
    let _g = serial();
    let Some(mut e) = engine(8) else { return };
    let mut b = Build::new(&mut e);
    let grid = grid4(&mut b);
    let end = b.after(grid, "pnt.foreach_end", &[]);
    b.done();
    cook(&mut e, &[grid, end], 0);
    assert_eq!(floats(&e, end, "P"), floats(&e, grid, "P"));
    assert_eq!(words(&e, end, "id"), [0, 1, 2, 3]);
}

/// `source` → For-Each (`params`) → Transform (fused with the next) moving
/// by `iteration * 0.25` on every axis → Transform scaling by `iterations`
/// → Attribute Math multiplying `P` by `iteration + 1` → End.
fn expr_block(b: &mut Build<'_>, source: NodeId, params: &[(&str, Value)]) -> NodeId {
    let begin = b.after(source, "pnt.foreach", params);
    let shift = b.after(begin, "pnt.transform", &[]);
    b.expr(
        shift,
        "translate",
        "iteration * 0.25",
        json!([0.0, 0.0, 0.0]),
    );
    let scale = b.after(shift, "pnt.transform", &[]);
    b.expr(scale, "uniform_scale", "iterations", json!(1.0));
    let grow = b.after(
        scale,
        "pnt.attribute_math",
        &[("a", json!("P")), ("operation", json!("multiply"))],
    );
    b.expr(
        grow,
        "constant",
        "iteration + 1",
        json!([1.0, 1.0, 1.0, 1.0]),
    );
    let end = b.after(grow, "pnt.foreach_end", &[]);
    b.wire(end, begin, "end");
    end
}

/// The four grid points `ids` as pass `k` of `n` of [`expr_block`] gives them.
fn expr_rows(ids: std::ops::Range<usize>, k: u32, n: u32) -> Vec<[f32; 3]> {
    let grid = [[-1.0, -1.0], [1.0, -1.0], [-1.0, 1.0], [1.0, 1.0]];
    let (k, n) = (k as f32, n as f32);
    let f = |v: f32| (v + 0.25 * k) * n * (k + 1.0);
    grid[ids]
        .iter()
        .map(|p| [f(p[0]), f(p[1]), f(0.0)])
        .collect()
}

#[test]
fn an_expression_reads_the_pass_in_count_mode() {
    let _g = serial();
    for fusion in [true, false] {
        let Some(mut e) = engine(8) else { return };
        e.set_fusion(fusion);
        let mut b = Build::new(&mut e);
        let grid = grid4(&mut b);
        let end = expr_block(&mut b, grid, &[("iterations", json!(4))]);
        b.done();
        let want: Vec<_> = (0..4).flat_map(|k| expr_rows(0..4, k, 4)).collect();
        for f in 0..3 {
            cook(&mut e, &[end], f);
            assert_rows(&floats(&e, end, "P"), &want, 1e-5);
            assert_eq!(e.fused_last_frame() > 0, fusion);
        }
    }
}

#[test]
fn an_expression_reads_the_pass_in_pieces_mode() {
    let _g = serial();
    let Some(mut e) = engine(8) else { return };
    let mut b = Build::new(&mut e);
    let grid = grid4(&mut b);
    let pieces = b.after(grid, "pnt.piece", &[("size", json!(1))]);
    let end = expr_block(
        &mut b,
        pieces,
        &[("mode", json!("pieces")), ("iterations", json!(4))],
    );
    b.done();
    let want: Vec<_> = (0..4)
        .flat_map(|k| expr_rows(k as usize..k as usize + 1, k, 4))
        .collect();
    for f in 0..2 {
        cook(&mut e, &[end], f);
        assert_rows(&floats(&e, end, "P"), &want, 1e-5);
    }
}

/// Outside a loop `iteration` is 0 of 1, before and after a block as well,
/// and it does not make a node cook every frame.
#[test]
fn outside_a_loop_the_pass_is_0_of_1() {
    let _g = serial();
    let Some(mut e) = engine(8) else { return };
    let mut b = Build::new(&mut e);
    let grid = grid4(&mut b);
    let before = b.after(grid, "pnt.transform", &[]);
    let source = "iteration + 10 * iterations";
    b.expr(before, "translate", source, json!([0.0, 0.0, 0.0]));
    let (_, end) = block(&mut b, before, &[("iterations", json!(3))]);
    let after = b.after(end, "pnt.transform", &[]);
    b.expr(after, "translate", source, json!([0.0, 0.0, 0.0]));
    b.done();
    e.set_frame(0);
    assert_eq!(e.cook(&[before], 0.0).unwrap(), 2);
    assert_rows(&floats(&e, before, "P")[..1], &[[9.0, 9.0, 10.0]], 1e-5);
    assert_eq!(e.cook(&[before], 0.1).unwrap(), 0, "nothing to cook");
    cook(&mut e, &[after], 2);
    let p = floats(&e, after, "P");
    assert_rows(
        &[p[0].clone(), p[8].clone()],
        &[[19.0, 19.0, 20.0], [21.0, 19.0, 20.0]],
        1e-5,
    );
}

/// An expression that reads another node's parameter gets that parameter's
/// value for the pass its own node is cooking; a loop inside the body makes
/// one pass per outer pass, so `iteration` in it is the outer loop's.
#[test]
fn the_pass_through_references_and_nested_blocks() {
    let _g = serial();
    let Some(mut e) = engine(8) else { return };
    let mut b = Build::new(&mut e);
    let grid = grid4(&mut b);
    let begin = b.after(grid, "pnt.foreach", &[("iterations", json!(3))]);
    let first = b.after(begin, "pnt.transform", &[]);
    b.expr(first, "uniform_scale", "iteration + 1", json!(1.0));
    let inner = b.after(first, "pnt.foreach", &[("iterations", json!(5))]);
    let second = b.after(inner, "pnt.transform", &[]);
    let source = format!("op('n{}').par.uniform_scale * 10 + iteration", first.0);
    b.expr(second, "translate", &source, json!([0.0, 0.0, 0.0]));
    let inner_end = b.after(second, "pnt.foreach_end", &[]);
    b.wire(inner_end, inner, "end");
    let end = b.after(inner_end, "pnt.foreach_end", &[]);
    b.wire(end, begin, "end");
    b.done();
    cook(&mut e, &[end], 0);
    let p = floats(&e, end, "P");
    assert_eq!(p.len(), 12);
    for k in 0..3 {
        let (s, t) = (k as f32 + 1.0, (k as f32 + 1.0) * 10.0 + k as f32);
        assert_rows(&p[k * 4..k * 4 + 1], &[[t - s, t - s, t]], 1e-5);
    }
}

/// A Solver's sub-steps are passes too.
#[test]
fn an_expression_reads_the_solver_sub_step() {
    let _g = serial();
    let Some(mut e) = engine(8) else { return };
    let mut b = Build::new(&mut e);
    let grid = grid4(&mut b);
    let solver = b.node("pnt.solver", &[("substeps", json!(4))]);
    b.wire(grid, solver, "init");
    let step = b.after(solver, "pnt.transform", &[]);
    b.expr(step, "translate", "iteration", json!([0.0, 0.0, 0.0]));
    b.wire(step, solver, "prev");
    b.done();
    cook(&mut e, &[step], 0);
    // 0 + 1 + 2 + 3.
    assert_rows(&floats(&e, step, "P")[..1], &[[5.0, 5.0, 6.0]], 1e-5);
}

/// An expression that fails in one pass uses the stored value there, and
/// the node shows the error although the later passes succeed.
#[test]
fn a_failing_pass_is_shown() {
    let _g = serial();
    let Some(mut e) = engine(8) else { return };
    let mut b = Build::new(&mut e);
    let grid = grid4(&mut b);
    let begin = b.after(grid, "pnt.foreach", &[("iterations", json!(3))]);
    let shift = b.after(begin, "pnt.transform", &[]);
    b.expr(
        shift,
        "translate",
        "2 / (iteration - 1)",
        json!([7.0, 7.0, 7.0]),
    );
    let end = b.after(shift, "pnt.foreach_end", &[]);
    b.wire(end, begin, "end");
    b.done();
    for f in 0..2 {
        cook(&mut e, &[end], f);
        let p = floats(&e, end, "P");
        assert_eq!([p[0][2], p[4][2], p[8][2]], [-2.0, 7.0, 2.0]);
        assert_eq!(
            e.error(shift),
            Some("expression for `translate`: division by zero")
        );
    }
    let mut b = Build::new(&mut e);
    b.expr(begin, "iterations", "1", json!(1));
    b.done();
    cook(&mut e, &[end], 2);
    assert_eq!(e.error(shift), None, "no pass fails now");
}

/// A body node inside a Pack reads the pass like any other, in an
/// expression of its own and in one written on the Pack's parameter.
#[test]
fn a_node_in_a_pack_in_a_block_reads_the_pass() {
    let _g = serial();
    let mut base = Registry::default();
    lsr_ops_pnt::register(&mut base);
    let driven = |node: u64, param: &str, expr: &str, value: Value| Edit::SetParam {
        node: NodeId(node),
        param: param.into(),
        value: Some(Param {
            value,
            expr: Some(expr.into()),
            bind: None,
        }),
    };
    let add = |id: u64, ty: String| Edit::AddNode {
        node: Node::new(NodeId(id), ty, format!("n{id}")),
    };
    let wire = |a: u64, b: u64, s: &str| Edit::Connect {
        wire: Wire::new(Endpoint::new(NodeId(a), "out"), Endpoint::new(NodeId(b), s)),
    };
    let mut def = PackDef::new("mover");
    def.summary = "Moves and scales by the pass.".into();
    for edit in [
        add(0, "pnt.transform".into()),
        driven(0, "translate", "iteration", json!([0.0, 0.0, 0.0])),
    ] {
        def.network.apply(&base, edit).unwrap();
    }
    def.inputs = vec![PackInput {
        name: "in".into(),
        targets: vec![Endpoint::new(NodeId(0), "in")],
    }];
    def.outputs = vec![PackOutput {
        name: "out".into(),
        source: Endpoint::new(NodeId(0), "out"),
    }];
    def.params = vec![PromotedParam {
        name: "size".into(),
        label: String::new(),
        default: json!(1.0),
        min: None,
        max: None,
        help: String::new(),
        targets: vec![ParamTarget {
            node: NodeId(0),
            param: "uniform_scale".into(),
        }],
    }];
    let mut packs = PackSet::default();
    packs.insert(def.clone());
    let registry = packs.register(&base).unwrap();
    let mut top = Network::default();
    for edit in [
        add(0, "pnt.points".into()),
        add(1, "pnt.foreach".into()),
        add(2, def.type_id()),
        add(3, "pnt.foreach_end".into()),
        Edit::SetParam {
            node: NodeId(0),
            param: "count".into(),
            value: Some(Param::constant(json!(4))),
        },
        Edit::SetParam {
            node: NodeId(0),
            param: "size".into(),
            value: Some(Param::constant(json!([2.0, 2.0, 0.0]))),
        },
        driven(2, "size", "iteration * 0.5", json!(1.0)),
        wire(0, 1, "in"),
        wire(1, 2, "in"),
        wire(2, 3, "in"),
        wire(3, 1, "end"),
    ] {
        top.apply(&registry, edit).unwrap();
    }
    let flat = packs.flatten(&top, &registry).unwrap();
    let Some(mut e) = engine(8) else { return };
    e.load(flat.network.clone()).unwrap();
    cook(&mut e, &[NodeId(3)], 0);
    let p = floats(&e, NodeId(3), "P");
    assert_eq!(p.len(), 16);
    for k in 0..4 {
        // The grid's first point, (−1, −1, 0).
        let (x, z) = (k as f32 * 0.5, k as f32);
        assert_rows(&p[k * 4..k * 4 + 1], &[[z - x, z - x, z]], 1e-5);
    }
}
