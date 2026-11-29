//! Threshold extraction from one checked, split winding arrangement.
use crate::build::{
    boolean::IntersectFilter,
    builder::GraphBuilder,
    sweep::{FillHandler, PositiveStrategy},
};
use crate::core::{
    graph::{OverlayGraph, OverlayNode},
    overlay::IntOverlayOptions,
    solver::Solver,
};
use crate::segm::{
    boolean::ShapeCountBoolean,
    segment::{Segment, SegmentFill},
};
use core::ops::ControlFlow;

/// Stores exact bottom/top windings before any threshold turns them into Boolean flags.
struct CountHandler<'a>(&'a mut [[ShapeCountBoolean; 2]]);
impl FillHandler<ShapeCountBoolean, i64> for CountHandler<'_> {
    type Output = ();
    /// Leaves ordinary fill handling unused; the count-aware sweep calls handle_counts.
    fn handle(
        &mut self,
        _: usize,
        _: &Segment<ShapeCountBoolean, i64>,
        _: SegmentFill,
    ) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }
    /// Stores each split edge's two adjacent integer winding counts exactly once.
    fn handle_counts(
        &mut self,
        index: usize,
        _: &Segment<ShapeCountBoolean, i64>,
        _: SegmentFill,
        bottom: ShapeCountBoolean,
        top: ShapeCountBoolean,
    ) -> ControlFlow<()> {
        self.0[index] = [bottom, top];
        ControlFlow::Continue(())
    }
    /// Completes the shared winding sweep without publishing geometry.
    fn finalize(self) {}
}
impl GraphBuilder<ShapeCountBoolean, OverlayNode, i64> {
    /// Fills caller-reserved adjacent windings using one ordinary positive-fill sweep.
    pub(crate) fn depth_counts(
        &mut self,
        solver: &Solver,
        segments: &[Segment<ShapeCountBoolean, i64>],
        counts: &mut [[ShapeCountBoolean; 2]],
    ) {
        self.sweep_runner
            .run::<(), PositiveStrategy, _>(solver, segments, CountHandler(counts));
    }
    /// Extracts a threshold from the immutable split arrangement and its exact retained windings.
    /// Subject winding >= depth intersects positive clip winding; no edge is split or resnapped.
    pub(crate) fn depth_graph(
        &mut self,
        depth: i32,
        counts: &[[ShapeCountBoolean; 2]],
        segments: &[Segment<ShapeCountBoolean, i64>],
        options: IntOverlayOptions<u128>,
        solver: &Solver,
    ) -> OverlayGraph<'_, i64> {
        self.fills.clear();
        self.fills.extend(counts.iter().map(|[bottom, top]| {
            u8::from(top.subj >= depth)
                | (u8::from(bottom.subj >= depth) << 1)
                | (u8::from(top.clip > 0) << 2)
                | (u8::from(bottom.clip > 0) << 3)
        }));
        self.build_links_by_filter::<IntersectFilter>(segments);
        self.boolean_graph(options, solver)
    }
}
