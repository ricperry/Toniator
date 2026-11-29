// Toniator local patch (2026-10-13): opt-in checked Boolean work; see PROVENANCE.md.
//! This module contains functionality to construct and manage overlays, which are used to perform
//! boolean operations (union, intersection, etc.) on polygons. It provides structures and methods to
//! manage subject and clip polygons and convert them into graphs for further operations.

use crate::core::fill_rule::FillRule;
use crate::core::integer::OverlayInt;
use crate::core::overlay::{ContourDirection, IntOverlayOptions, Overlay, ShapeType};
use crate::core::overlay_rule::OverlayRule;
use crate::core::solver::Solver;
use crate::float::graph::FloatOverlayGraph;
use crate::float::hierarchy::FloatFlatShapeHierarchy;
use crate::i_shape::source::float::resource::ShapeResource;
use alloc::vec::Vec;
use core::marker::PhantomData;
use i_float::adapter::FloatPointAdapter;
use i_float::float::compatible::FloatPointCompatible;
use i_float::float::number::FloatNumber;
use i_float::float::rect::FloatRect;
use i_float::int::number::int::IntNumber;
use i_float::int::number::uint::UIntNumber;
use i_float::int::number::wide_int::WideIntNumber;
use i_shape::base::data::Shapes;
use i_shape::flat::buffer::FlatContoursBuffer;
use i_shape::flat::float::FloatFlatContoursBuffer;
use i_shape::float::adapter::ShapesToFloat;
use i_shape::float::despike::DeSpikeContour;
use i_shape::float::simple::SimplifyContour;

/// Options for float overlay extraction.
///
/// `F` is the floating-point scalar type (`f32` or `f64`). `I` is the integer engine
/// (`i16`, `i32`, or `i64`) used internally for float-to-integer conversion and
/// precision limits. The default integer engine is `i32`.
#[derive(Debug, Clone, Copy)]
pub struct OverlayOptions<F: FloatNumber, I: IntNumber = i32> {
    /// Preserve collinear points in the input before Boolean operations.
    pub preserve_input_collinear: bool,

    /// Desired direction for output contours (default outer: CCW / hole: CW).
    pub output_direction: ContourDirection,

    /// Preserve collinear points in the output after Boolean operations.
    pub preserve_output_collinear: bool,

    /// Minimum area threshold to include a contour in the result.
    pub min_output_area: F,

    /// If true, extract OGC-valid shapes.
    pub ogc: bool,

    /// If true, the result will be cleaned from precision-related issues
    /// such as duplicate or nearly identical points. Especially useful for `f32` coordinates.
    pub clean_result: bool,

    phantom_data: PhantomData<I>,
}

/// This struct is essential for describing and uploading the geometry or shapes required to construct an `FloatOverlay`. It prepares the necessary data for boolean operations.
pub struct FloatOverlay<P: FloatPointCompatible, I: OverlayInt = i32> {
    pub(super) overlay: Overlay<I>,
    pub(super) clean_result: bool,
    pub(super) adapter: FloatPointAdapter<P, I>,
}

impl<P, I> FloatOverlay<P, I>
where
    P: FloatPointCompatible,
    I: OverlayInt,
{
    /// Constructs a new `FloatOverlay`, a builder for overlaying geometric shapes
    /// by converting float-based geometry to integer space, using a pre-configured adapter.
    ///
    /// - `adapter`: A `FloatPointAdapter` instance responsible for coordinate conversion between
    ///   float and integer values, ensuring accuracy during geometric transformations.
    /// - `capacity`: Initial capacity for storing segments, ideally matching the total number of
    ///   segments for efficient memory allocation.
    #[inline]
    pub fn with_adapter(adapter: FloatPointAdapter<P, I>, capacity: usize) -> Self {
        Self::new_custom(adapter, Default::default(), Default::default(), capacity)
    }

    /// Constructs a new `FloatOverlay`, a builder for overlaying geometric shapes
    /// by converting float-based geometry to integer space, using a pre-configured adapter.
    ///
    /// - `adapter`: A `FloatPointAdapter` instance responsible for coordinate conversion between
    ///   float and integer values, ensuring accuracy during geometric transformations.
    /// - `options`: Adjust custom behavior.
    /// - `solver`: Type of solver to use.
    /// - `capacity`: Initial capacity for storing segments, ideally matching the total number of
    ///   segments for efficient memory allocation.
    #[inline]
    pub fn new_custom(
        adapter: FloatPointAdapter<P, I>,
        options: OverlayOptions<P::Scalar, I>,
        solver: Solver,
        capacity: usize,
    ) -> Self {
        let clean_result = options.clean_result;
        let overlay = Overlay::new_custom(capacity, options.int_with_adapter(&adapter), solver);
        Self {
            overlay,
            clean_result,
            adapter,
        }
    }

    /// Constructs a new `FloatOverlay`, a builder for overlaying geometric shapes
    /// by converting float-based geometry to integer space, using a pre-configured adapter.
    /// - `options`: Adjust custom behavior.
    /// - `solver`: Type of solver to use.
    /// - `capacity`: Initial capacity for storing segments, ideally matching the total number of
    ///   segments for efficient memory allocation.
    #[inline]
    pub fn new_empty(
        options: OverlayOptions<P::Scalar, I>,
        solver: Solver,
        capacity: usize,
    ) -> Self {
        let clean_result = options.clean_result;
        let adapter = FloatPointAdapter::new_conservative(FloatRect::zero());
        let overlay = Overlay::new_custom(capacity, options.int_default(), solver);
        Self {
            overlay,
            clean_result,
            adapter,
        }
    }

    /// Creates a new `FloatOverlay` instance and initializes it with subject and clip shapes.
    /// - `subj`: A `ShapeResource` that define the subject.
    /// - `clip`: A `ShapeResource` that define the clip.
    ///   `ShapeResource` can be one of the following:
    ///     - `Contour`: A contour representing a closed path. This path is interpreted as closed, so it doesn’t require the start and endpoint to be the same for processing.
    ///     - `Contours`: A collection of contours, each representing a closed path.
    ///     - `Shapes`: A collection of shapes, where each shape may consist of multiple contours.
    ///
    /// # Example
    ///
    /// ```
    /// use i_overlay::core::fill_rule::FillRule;
    /// use i_overlay::core::overlay_rule::OverlayRule;
    /// use i_overlay::float::overlay::FloatOverlay;
    ///
    /// let subj = vec![[0.0, 0.0], [0.0, 5.0], [5.0, 5.0], [5.0, 0.0]];
    /// let clip = vec![[2.0, 2.0], [2.0, 4.0], [4.0, 4.0], [4.0, 2.0]];
    ///
    /// let mut overlay = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(&subj, &clip);
    /// let result = overlay.overlay(OverlayRule::Difference, FillRule::EvenOdd);
    ///
    /// assert_eq!(result.len(), 1);
    /// ```
    pub fn from_subj_and_clip<R0, R1>(subj: &R0, clip: &R1) -> Self
    where
        R0: ShapeResource<P> + ?Sized,
        R1: ShapeResource<P> + ?Sized,
    {
        let iter = subj.iter_paths().chain(clip.iter_paths()).flatten();
        let adapter = FloatPointAdapter::with_iter_conservative(iter);
        let subj_capacity = subj.iter_paths().fold(0, |s, c| s + c.len());
        let clip_capacity = clip.iter_paths().fold(0, |s, c| s + c.len());

        Self::with_adapter(adapter, subj_capacity + clip_capacity)
            .unsafe_add_source(subj, ShapeType::Subject)
            .unsafe_add_source(clip, ShapeType::Clip)
    }

    /// Creates a new `FloatOverlay` instance and initializes it with subject and clip shapes.
    /// - `subj`: A `ShapeResource` that define the subject.
    /// - `clip`: A `ShapeResource` that define the clip.
    ///   `ShapeResource` can be one of the following:
    ///     - `Contour`: A contour representing a closed path. This path is interpreted as closed, so it doesn’t require the start and endpoint to be the same for processing.
    ///     - `Contours`: A collection of contours, each representing a closed path.
    ///     - `Shapes`: A collection of shapes, where each shape may consist of multiple contours.
    /// - `options`: Adjust custom behavior.
    /// - `solver`: Type of solver to use.
    pub fn from_subj_and_clip_custom<R0, R1>(
        subj: &R0,
        clip: &R1,
        options: OverlayOptions<P::Scalar, I>,
        solver: Solver,
    ) -> Self
    where
        R0: ShapeResource<P> + ?Sized,
        R1: ShapeResource<P> + ?Sized,
    {
        let iter = subj.iter_paths().chain(clip.iter_paths()).flatten();
        let adapter = FloatPointAdapter::with_iter_conservative(iter);
        let subj_capacity = subj.iter_paths().fold(0, |s, c| s + c.len());
        let clip_capacity = clip.iter_paths().fold(0, |s, c| s + c.len());

        Self::new_custom(adapter, options, solver, subj_capacity + clip_capacity)
            .unsafe_add_source(subj, ShapeType::Subject)
            .unsafe_add_source(clip, ShapeType::Clip)
    }

    /// Creates a new `FloatOverlay` instance and initializes it with subject and clip shapes.
    /// - `subj`: A `ShapeResource` that define the subject.
    ///   `ShapeResource` can be one of the following:
    ///     - `Contour`: A contour representing a closed path. This path is interpreted as closed, so it doesn’t require the start and endpoint to be the same for processing.
    ///     - `Contours`: A collection of contours, each representing a closed path.
    ///     - `Shapes`: A collection of shapes, where each shape may consist of multiple contours.
    pub fn from_subj<R>(subj: &R) -> Self
    where
        R: ShapeResource<P> + ?Sized,
    {
        let iter = subj.iter_paths().flatten();
        let adapter = FloatPointAdapter::with_iter_conservative(iter);
        let subj_capacity = subj.iter_paths().fold(0, |s, c| s + c.len());

        Self::with_adapter(adapter, subj_capacity).unsafe_add_source(subj, ShapeType::Subject)
    }

    /// Creates a new `FloatOverlay` instance and initializes it with subject.
    /// - `subj`: A `ShapeResource` that define the subject.
    ///   `ShapeResource` can be one of the following:
    ///     - `Contour`: A contour representing a closed path. This path is interpreted as closed, so it doesn’t require the start and endpoint to be the same for processing.
    ///     - `Contours`: A collection of contours, each representing a closed path.
    ///     - `Shapes`: A collection of shapes, where each shape may consist of multiple contours.
    /// - `options`: Adjust custom behavior.
    /// - `solver`: Type of solver to use.
    pub fn from_subj_custom<R>(
        subj: &R,
        options: OverlayOptions<P::Scalar, I>,
        solver: Solver,
    ) -> Self
    where
        R: ShapeResource<P> + ?Sized,
    {
        let iter = subj.iter_paths().flatten();
        let adapter = FloatPointAdapter::with_iter_conservative(iter);
        let subj_capacity = subj.iter_paths().fold(0, |s, c| s + c.len());

        Self::new_custom(adapter, options, solver, subj_capacity)
            .unsafe_add_source(subj, ShapeType::Subject)
    }

    /// Adds a shapes to the overlay.
    /// - `resource`: A `ShapeResource` that define subject or clip.
    ///   `ShapeResource` can be one of the following:
    ///     - `Contour`: A contour representing a closed path. This path is interpreted as closed, so it doesn’t require the start and endpoint to be the same for processing.
    ///     - `Contours`: A collection of contours, each representing a closed path.
    ///     - `Shapes`: A collection of shapes, where each shape may consist of multiple contours.
    /// - `shape_type`: Specifies the role of the added paths in the overlay operation, either as `Subject` or `Clip`.
    #[inline]
    pub fn unsafe_add_source<R: ShapeResource<P> + ?Sized>(
        mut self,
        resource: &R,
        shape_type: ShapeType,
    ) -> Self {
        self.add_source(resource, shape_type);
        self
    }

    /// Adds a closed path to the overlay.
    /// - `contour`: A contour representing a closed path. This path is interpreted as closed, so it doesn’t require the start and endpoint to be the same for processing.
    /// - `shape_type`: Specifies the role of the added path in the overlay operation, either as `Subject` or `Clip`.
    /// - **Safety**: Marked `unsafe` because it assumes the path is fully contained within the bounding box.
    #[inline]
    pub fn unsafe_add_contour(mut self, contour: &[P], shape_type: ShapeType) -> Self {
        self.overlay.add_path_iter(
            contour.iter().map(|p| self.adapter.float_to_int(p)),
            shape_type,
        );
        self
    }

    #[inline]
    pub fn clear(&mut self) {
        self.overlay.clear();
    }

    #[inline]
    fn add_source<R: ShapeResource<P> + ?Sized>(&mut self, resource: &R, shape_type: ShapeType) {
        for contour in resource.iter_paths() {
            self.overlay.add_path_iter(
                contour.iter().map(|p| self.adapter.float_to_int(p)),
                shape_type,
            );
        }
    }

    #[inline]
    fn update_adapter(&mut self, adapter: FloatPointAdapter<P, I>) {
        if self.overlay.options.min_output_area != I::WideUInt::ZERO {
            let inv_scale = self.adapter.inv_scale().to_f64();
            let area = self.overlay.options.min_output_area.to_f64() * inv_scale * inv_scale;
            self.overlay.options.min_output_area = adapter
                .round_sqr_len_to_int(P::Scalar::from_float(area))
                .to_uint();
        }
        self.adapter = adapter;
    }

    /// Reinit `FloatOverlay` instance and initializes it with subject and clip shapes.
    /// - `subj`: A `ShapeResource` that define the subject.
    /// - `clip`: A `ShapeResource` that define the clip.
    ///   `ShapeResource` can be one of the following:
    ///     - `Contour`: A contour representing a closed path. This path is interpreted as closed, so it doesn’t require the start and endpoint to be the same for processing.
    ///     - `Contours`: A collection of contours, each representing a closed path.
    ///     - `Shapes`: A collection of shapes, where each shape may consist of multiple contours.
    ///
    /// The current integer `min_output_area` is converted back to float area using
    /// the previous adapter, then rounded to the new adapter's integer scale.
    /// This approximately preserves the threshold in float units; repeated reinitialization
    /// can lose precision. A threshold rounded to zero stays zero on subsequent calls.
    /// An overlay created with `new_empty` starts with a zero threshold, so the
    /// `min_output_area` originally passed to `new_empty` is not restored.
    pub fn reinit_with_subj_and_clip<R0, R1>(&mut self, subj: &R0, clip: &R1)
    where
        R0: ShapeResource<P> + ?Sized,
        R1: ShapeResource<P> + ?Sized,
    {
        self.clear();

        let iter = subj.iter_paths().chain(clip.iter_paths()).flatten();
        self.update_adapter(FloatPointAdapter::with_iter_conservative(iter));
        self.add_source(subj, ShapeType::Subject);
        self.add_source(clip, ShapeType::Clip);
    }

    /// Reinit `FloatOverlay` instance and initializes it with subject
    /// - `subj`: A `ShapeResource` that define the subject.
    ///   `ShapeResource` can be one of the following:
    ///     - `Contour`: A contour representing a closed path. This path is interpreted as closed, so it doesn’t require the start and endpoint to be the same for processing.
    ///     - `Contours`: A collection of contours, each representing a closed path.
    ///     - `Shapes`: A collection of shapes, where each shape may consist of multiple contours.
    ///
    /// The current integer `min_output_area` is converted back to float area using
    /// the previous adapter, then rounded to the new adapter's integer scale.
    /// This approximately preserves the threshold in float units; repeated reinitialization
    /// can lose precision. A threshold rounded to zero stays zero on subsequent calls.
    /// An overlay created with `new_empty` starts with a zero threshold, so the
    /// `min_output_area` originally passed to `new_empty` is not restored.
    pub fn reinit_with_subj<R>(&mut self, subj: &R)
    where
        R: ShapeResource<P> + ?Sized,
    {
        self.clear();
        let iter = subj.iter_paths().flatten();
        self.update_adapter(FloatPointAdapter::with_iter_conservative(iter));
        self.add_source(subj, ShapeType::Subject);
    }

    /// Convert into `FloatOverlayGraph` from the added paths or shapes using the specified build rule. This graph is the foundation for executing boolean operations, allowing for the analysis and manipulation of the geometric data. The `OverlayGraph` created by this method represents a preprocessed state of the input shapes, optimized for the application of boolean operations based on the provided build rule.
    /// - `fill_rule`: Specifies the rule for determining filled areas within the shapes, influencing how the resulting graph represents intersections and unions.
    #[inline]
    pub fn build_graph_view(&mut self, fill_rule: FillRule) -> Option<FloatOverlayGraph<'_, P, I>> {
        let graph = self.overlay.build_graph_view(fill_rule)?;
        Some(FloatOverlayGraph::new(
            graph,
            self.adapter.clone(),
            self.clean_result,
        ))
    }

    /// Executes a single Boolean operation on the current geometry using the specified overlay and build rules.
    /// This method provides a streamlined approach for performing a Boolean operation without generating
    /// an entire `FloatOverlayGraph`. Ideal for cases where only one Boolean operation is needed, `overlay`
    /// saves on computational resources by building only the necessary links, optimizing CPU usage by 0-20%
    /// compared to a full graph-based approach.
    ///
    /// ### Parameters:
    /// - `overlay_rule`: The boolean operation rule to apply, determining how shapes are combined or subtracted.
    /// - `fill_rule`: Fill rule to determine filled areas (non-zero, even-odd, positive, negative).
    /// - Returns: A vector of `Shapes<P>` that meet the specified area criteria, representing the cleaned-up geometric result.
    /// # Shape Representation
    /// The output is a `Shapes<P>`, where:
    /// - The outer `Vec<Shape<P>>` represents a set of shapes.
    /// - Each shape `Vec<Contour<P>>` represents a collection of paths, where the first path is the outer boundary, and all subsequent paths are holes in this boundary.
    /// - Each path `Vec<P>` is a sequence of points, forming a closed path.
    ///
    /// Note: Outer boundary paths have a counterclockwise order, and holes have a clockwise order.
    /// ### Usage:
    /// This function is suitable when a single, optimized Boolean operation is required on the provided
    /// geometry. For example:
    ///
    /// ```rust
    /// use i_float::float::compatible::FloatPointCompatible;
    /// use i_overlay::float::overlay::FloatOverlay;
    /// use i_overlay::core::fill_rule::FillRule;
    /// use i_overlay::core::overlay_rule::OverlayRule;
    ///
    /// let left_rect = vec![[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]];
    /// let right_rect = vec![[1.0, 0.0], [1.0, 1.0], [2.0, 1.0], [2.0, 0.0]];
    /// let mut overlay = FloatOverlay::with_subj_and_clip(&left_rect, &right_rect);
    ///
    /// let result_shapes = overlay.overlay(OverlayRule::Union, FillRule::EvenOdd);
    /// ```
    ///
    /// This method is particularly useful in scenarios where the geometry only needs one overlay operation
    /// without subsequent modifications. By excluding unnecessary graph structures, it optimizes performance,
    /// particularly for complex or resource-intensive geometries.
    #[inline]
    pub fn overlay(&mut self, overlay_rule: OverlayRule, fill_rule: FillRule) -> Shapes<P> {
        let preserve_output_collinear = self.overlay.options.preserve_output_collinear;
        let shapes = self.overlay.overlay(overlay_rule, fill_rule);
        let mut float = shapes.to_float(&self.adapter);

        if self.clean_result {
            if preserve_output_collinear {
                float.despike_contour(&self.adapter);
            } else {
                float.simplify_contour(&self.adapter);
            }
        }

        float
    }

    /// Executes a Boolean operation and returns flat float shapes together with
    /// their immediate nesting relationships.
    #[inline]
    pub fn overlay_hierarchy(
        &mut self,
        overlay_rule: OverlayRule,
        fill_rule: FillRule,
    ) -> FloatFlatShapeHierarchy<P> {
        let preserve_output_collinear = self.overlay.options.preserve_output_collinear;
        let hierarchy = self.overlay.overlay_hierarchy(overlay_rule, fill_rule);
        FloatFlatShapeHierarchy::from_int(
            hierarchy,
            &self.adapter,
            self.clean_result,
            preserve_output_collinear,
        )
    }

    /// Executes a single Boolean operation and writes the result into a flat contour buffer.
    ///
    /// This is a lower-allocation alternative to [`Self::overlay`] when you want flat contour
    /// output (`points` + `ranges`) instead of nested `Shapes<P>`.
    ///
    /// - `overlay_rule`: The Boolean operation to apply.
    /// - `fill_rule`: Fill rule used to determine interior regions.
    /// - `output`: Destination [`FloatFlatContoursBuffer`] that receives resulting contours.
    ///   Existing buffer contents are replaced.
    #[inline]
    pub fn overlay_into(
        &mut self,
        overlay_rule: OverlayRule,
        fill_rule: FillRule,
        output: &mut FloatFlatContoursBuffer<P>,
    ) {
        let preserve_output_collinear = self.overlay.options.preserve_output_collinear;
        let mut int_output = FlatContoursBuffer::<I>::with_capacity(0);
        self.overlay
            .overlay_into(overlay_rule, fill_rule, &mut int_output);
        let iter = int_output
            .points
            .iter()
            .map(|p| self.adapter.int_to_float(p));
        output.set_with_iter(iter, &int_output.ranges);

        if self.clean_result {
            if preserve_output_collinear {
                output.despike_contour(&self.adapter);
            } else {
                output.simplify_contour(&self.adapter);
            }
        }
    }
}

impl<P: FloatPointCompatible> FloatOverlay<P> {
    /// Creates a new `FloatOverlay` instance and initializes it with subject and clip shapes.
    /// Uses the default integer engine (`i32`).
    #[inline]
    pub fn with_subj_and_clip<R0, R1>(subj: &R0, clip: &R1) -> Self
    where
        R0: ShapeResource<P> + ?Sized,
        R1: ShapeResource<P> + ?Sized,
    {
        Self::from_subj_and_clip(subj, clip)
    }

    /// Creates a new `FloatOverlay` instance and initializes it with subject and clip shapes.
    /// Uses the default integer engine (`i32`).
    #[inline]
    pub fn with_subj_and_clip_custom<R0, R1>(
        subj: &R0,
        clip: &R1,
        options: OverlayOptions<P::Scalar, i32>,
        solver: Solver,
    ) -> Self
    where
        R0: ShapeResource<P> + ?Sized,
        R1: ShapeResource<P> + ?Sized,
    {
        Self::from_subj_and_clip_custom(subj, clip, options, solver)
    }

    /// Creates a new `FloatOverlay` instance and initializes it with subject.
    /// Uses the default integer engine (`i32`).
    #[inline]
    pub fn with_subj<R>(subj: &R) -> Self
    where
        R: ShapeResource<P> + ?Sized,
    {
        Self::from_subj(subj)
    }

    /// Creates a new `FloatOverlay` instance and initializes it with subject.
    /// Uses the default integer engine (`i32`).
    #[inline]
    pub fn with_subj_custom<R>(
        subj: &R,
        options: OverlayOptions<P::Scalar, i32>,
        solver: Solver,
    ) -> Self
    where
        R: ShapeResource<P> + ?Sized,
    {
        Self::from_subj_custom(subj, options, solver)
    }
}

impl<F: FloatNumber, I: IntNumber> Default for OverlayOptions<F, I> {
    fn default() -> Self {
        let clean_result = F::BITS <= I::BITS;
        Self {
            preserve_input_collinear: false,
            output_direction: ContourDirection::CounterClockwise,
            preserve_output_collinear: false,
            min_output_area: F::from_float(0.0),
            ogc: false,
            clean_result,
            phantom_data: Default::default(),
        }
    }
}

impl<T: FloatNumber, I: IntNumber> OverlayOptions<T, I> {
    pub(crate) fn int_with_adapter<P: FloatPointCompatible<Scalar = T>>(
        &self,
        adapter: &FloatPointAdapter<P, I>,
    ) -> IntOverlayOptions<I::WideUInt> {
        IntOverlayOptions {
            preserve_input_collinear: self.preserve_input_collinear,
            output_direction: self.output_direction,
            preserve_output_collinear: self.preserve_output_collinear,
            min_output_area: adapter.round_sqr_len_to_int(self.min_output_area).to_uint(),
            ogc: self.ogc,
        }
    }

    pub(crate) fn int_default(&self) -> IntOverlayOptions<I::WideUInt> {
        IntOverlayOptions {
            preserve_input_collinear: self.preserve_input_collinear,
            output_direction: self.output_direction,
            preserve_output_collinear: self.preserve_output_collinear,
            min_output_area: I::WideUInt::ZERO,
            ogc: self.ogc,
        }
    }

    pub fn ogc() -> Self {
        let clean_result = T::BITS <= I::BITS;
        Self {
            preserve_input_collinear: false,
            output_direction: ContourDirection::CounterClockwise,
            preserve_output_collinear: false,
            min_output_area: T::from_float(0.0),
            ogc: true,
            clean_result,
            phantom_data: Default::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::core::fill_rule::FillRule;
    use crate::core::overlay_rule::OverlayRule;
    use crate::float::overlay::{FloatOverlay, OverlayOptions};
    use alloc::vec;

    #[test]
    fn test_contour_fixed() {
        let left_rect = [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]];
        let right_rect = [[1.0, 0.0], [1.0, 1.0], [2.0, 1.0], [2.0, 0.0]];

        let shapes = FloatOverlay::with_subj_and_clip(&left_rect, &right_rect)
            .overlay(OverlayRule::Union, FillRule::EvenOdd);

        assert_eq!(shapes.len(), 1);
        assert_eq!(shapes[0].len(), 1);
        assert_eq!(shapes[0][0].len(), 4);
    }

    #[test]
    fn test_contour_vec() {
        let left_rect = vec![[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]];
        let right_rect = vec![[1.0, 0.0], [1.0, 1.0], [2.0, 1.0], [2.0, 0.0]];

        let shapes = FloatOverlay::with_subj_and_clip(&left_rect, &right_rect)
            .overlay(OverlayRule::Union, FillRule::EvenOdd);

        assert_eq!(shapes.len(), 1);
        assert_eq!(shapes[0].len(), 1);
        assert_eq!(shapes[0][0].len(), 4);
    }

    #[test]
    fn test_custom_int_engines() {
        let left_rect = [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]];
        let right_rect = [[1.0, 0.0], [1.0, 1.0], [2.0, 1.0], [2.0, 0.0]];

        let low = FloatOverlay::<[f64; 2], i16>::from_subj_and_clip(&left_rect, &right_rect)
            .overlay(OverlayRule::Union, FillRule::EvenOdd);
        let high = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(&left_rect, &right_rect)
            .overlay(OverlayRule::Union, FillRule::EvenOdd);

        assert_eq!(low[0][0].len(), 4);
        assert_eq!(high[0][0].len(), 4);
    }

    #[test]
    fn test_options_clean_result_depends_on_int_bits() {
        assert!(!OverlayOptions::<f64, i32>::default().clean_result);
        assert!(OverlayOptions::<f64, i64>::default().clean_result);
        assert!(!OverlayOptions::<f32, i16>::default().clean_result);
        assert!(OverlayOptions::<f32, i32>::default().clean_result);
    }

    #[test]
    fn test_contour_slice() {
        let left_rect = [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]];
        let right_rect = [[1.0, 0.0], [1.0, 1.0], [2.0, 1.0], [2.0, 0.0]];

        let shapes = FloatOverlay::with_subj_and_clip(left_rect.as_slice(), right_rect.as_slice())
            .overlay(OverlayRule::Union, FillRule::EvenOdd);

        assert_eq!(shapes.len(), 1);
        assert_eq!(shapes[0].len(), 1);
        assert_eq!(shapes[0][0].len(), 4);
    }

    #[test]
    fn test_contours_vec() {
        let rects = vec![
            vec![[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]],
            vec![[0.0, 1.0], [0.0, 2.0], [1.0, 2.0], [1.0, 1.0]],
            vec![[1.0, 1.0], [1.0, 2.0], [2.0, 2.0], [2.0, 1.0]],
        ];
        let right_bottom_rect = vec![[1.0, 0.0], [1.0, 1.0], [2.0, 1.0], [2.0, 0.0]];

        let shapes = FloatOverlay::with_subj_and_clip(&rects.as_slice(), &right_bottom_rect)
            .overlay(OverlayRule::Union, FillRule::EvenOdd);

        assert_eq!(shapes.len(), 1);
        assert_eq!(shapes[0].len(), 1);
        assert_eq!(shapes[0][0].len(), 4);
    }

    #[test]
    fn test_contours_slice() {
        let rects = vec![
            vec![[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]],
            vec![[0.0, 1.0], [0.0, 2.0], [1.0, 2.0], [1.0, 1.0]],
            vec![[1.0, 1.0], [1.0, 2.0], [2.0, 2.0], [2.0, 1.0]],
        ];
        let right_bottom_rect = vec![[1.0, 0.0], [1.0, 1.0], [2.0, 1.0], [2.0, 0.0]];

        let shapes =
            FloatOverlay::with_subj_and_clip(rects.as_slice(), right_bottom_rect.as_slice())
                .overlay(OverlayRule::Union, FillRule::EvenOdd);

        assert_eq!(shapes.len(), 1);
        assert_eq!(shapes[0].len(), 1);
        assert_eq!(shapes[0][0].len(), 4);
    }

    #[test]
    fn test_shapes() {
        let shapes = vec![vec![
            vec![[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]],
            vec![[0.0, 1.0], [0.0, 2.0], [1.0, 2.0], [1.0, 1.0]],
            vec![[1.0, 1.0], [1.0, 2.0], [2.0, 2.0], [2.0, 1.0]],
        ]];
        let right_bottom_rect = vec![[1.0, 0.0], [1.0, 1.0], [2.0, 1.0], [2.0, 0.0]];

        let shapes = FloatOverlay::with_subj_and_clip(&shapes, &right_bottom_rect)
            .overlay(OverlayRule::Union, FillRule::EvenOdd);

        assert_eq!(shapes.len(), 1);
        assert_eq!(shapes[0].len(), 1);
        assert_eq!(shapes[0][0].len(), 4);
    }

    #[test]
    fn test_different_resource() {
        let res_0 = vec![vec![
            vec![[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]],
            vec![[0.0, 1.0], [0.0, 2.0], [1.0, 2.0], [1.0, 1.0]],
            vec![[1.0, 1.0], [1.0, 2.0], [2.0, 2.0], [2.0, 1.0]],
        ]];

        let res_1 = [[1.0, 0.0], [1.0, 1.0], [2.0, 1.0], [2.0, 0.0]];

        let shapes = FloatOverlay::with_subj_and_clip(&res_0, &res_1.as_slice())
            .overlay(OverlayRule::Union, FillRule::EvenOdd);

        assert_eq!(shapes.len(), 1);
        assert_eq!(shapes[0].len(), 1);
        assert_eq!(shapes[0][0].len(), 4);
    }

    #[test]
    fn test_grid() {
        let subj = vec![
            vec![vec![
                [175.0, 475.0],
                [175.0, 375.0],
                [275.0, 375.0],
                [275.0, 475.0],
            ]],
            vec![vec![
                [175.0, 325.0],
                [175.0, 225.0],
                [275.0, 225.0],
                [275.0, 325.0],
            ]],
            vec![vec![
                [175.0, 175.0],
                [175.0, 75.0],
                [275.0, 75.0],
                [275.0, 175.0],
            ]],
            vec![vec![
                [325.0, 475.0],
                [325.0, 375.0],
                [425.0, 375.0],
                [425.0, 475.0],
            ]],
            vec![vec![
                [325.0, 325.0],
                [325.0, 225.0],
                [425.0, 225.0],
                [425.0, 325.0],
            ]],
            vec![vec![
                [325.0, 175.0],
                [325.0, 75.0],
                [425.0, 75.0],
                [425.0, 175.0],
            ]],
            vec![vec![
                [475.0, 475.0],
                [475.0, 375.0],
                [575.0, 375.0],
                [575.0, 475.0],
            ]],
            vec![vec![
                [475.0, 325.0],
                [475.0, 225.0],
                [575.0, 225.0],
                [575.0, 325.0],
            ]],
            vec![vec![
                [475.0, 175.0],
                [475.0, 75.0],
                [575.0, 75.0],
                [575.0, 175.0],
            ]],
        ];

        let clip = vec![
            vec![vec![
                [250.0, 400.0],
                [250.0, 300.0],
                [350.0, 300.0],
                [350.0, 400.0],
            ]],
            vec![vec![
                [250.0, 250.0],
                [250.0, 150.0],
                [350.0, 150.0],
                [350.0, 250.0],
            ]],
            vec![vec![
                [400.0, 400.0],
                [400.0, 300.0],
                [500.0, 300.0],
                [500.0, 400.0],
            ]],
            vec![vec![
                [400.0, 250.0],
                [400.0, 150.0],
                [500.0, 150.0],
                [500.0, 250.0],
            ]],
        ];

        let mut overlay = FloatOverlay::with_subj_and_clip(&subj, &clip);

        let result = overlay.overlay(OverlayRule::Intersect, FillRule::EvenOdd);

        assert_eq!(result.len(), 16);
    }
}

impl<P: FloatPointCompatible> FloatOverlay<P, i64> {
    /// Refines the original quantized input by exactly4 while retaining its common floating origin.
    /// The checked conservative adapter validates the finer range before any solver input changes.
    /// Its directed/inverse scales must retain the exact power-of-two relation; unavailable ranges
    /// or storage decline the optional attempt. Ordinary checked overlays remain unchanged.
    /// # Errors
    /// Returns checked cleanup, cancellation, work, convergence or certificate failures.
    pub fn overlay_checked_refined(
        &self,
        overlay_rule: OverlayRule,
        fill_rule: FillRule,
        control: &mut crate::core::checked::CheckedOverlayControl<'_>,
    ) -> Result<Option<(Shapes<P>, u128)>, crate::core::checked::CheckedOverlayError>
    where
        P: FloatPointCompatible<Scalar = f64>,
    {
        if self.clean_result {
            return Err(crate::core::checked::CheckedOverlayError::UncertifiedCleanup);
        }
        let factor = P::Scalar::from_float(4.0);
        let Ok(adapter) = FloatPointAdapter::<P, i64>::try_with_scale_conservative(
            *self.adapter.rect(),
            self.adapter.dir_scale() * factor,
        ) else {
            return Ok(None);
        };
        let original_offset = self.adapter.offset();
        let refined_offset = adapter.offset();
        if original_offset.x() != refined_offset.x()
            || original_offset.y() != refined_offset.y()
            || adapter.inv_scale() * factor != self.adapter.inv_scale()
        {
            return Ok(None);
        }
        let Some(result) =
            self.overlay
                .overlay_checked_refined(overlay_rule, fill_rule, control)?
        else {
            return Ok(None);
        };
        // The exact lift can enclose an original snapped endpoint just outside the finer
        // adapter's original float box. Read back on the validated common affine frame without
        // applying that unrelated input-box assertion to already-checked integer output.
        let inverse = adapter.inv_scale();
        let shapes = result
            .shapes
            .iter()
            .map(|shape| {
                shape
                    .iter()
                    .map(|contour| {
                        contour
                            .iter()
                            .map(|point| {
                                P::from_xy(
                                    P::Scalar::from_int(point.x) * inverse + refined_offset.x(),
                                    P::Scalar::from_int(point.y) * inverse + refined_offset.y(),
                                )
                            })
                            .collect()
                    })
                    .collect()
            })
            .collect();
        Ok(Some((shapes, result.doubled_area)))
    }

    /// Converts all positive subject-depth thresholds from one checked integer arrangement.
    /// Cleanup stays disabled and every level uses the unchanged common adapter readback.
    /// # Errors
    /// Returns checked depth, allocation, cancellation or uncertified-cleanup failures.
    pub fn into_overlay_checked_depths(
        self,
        maximum_depth: usize,
        control: &mut crate::core::checked::CheckedOverlayControl<'_>,
    ) -> Result<(Vec<Shapes<P>>, u128), crate::core::checked::CheckedOverlayError> {
        if self.clean_result {
            return Err(crate::core::checked::CheckedOverlayError::UncertifiedCleanup);
        }
        let Self {
            overlay, adapter, ..
        } = self;
        let (levels, area) = overlay.into_overlay_checked_depths(maximum_depth, control)?;
        let mut converted = Vec::new();
        converted
            .try_reserve_exact(levels.len())
            .map_err(|_| crate::core::checked::CheckedOverlayError::Allocation)?;
        for shapes in levels {
            control.check_cancelled()?;
            converted.push(shapes.to_float(&adapter));
        }
        control.check_cancelled()?;
        Ok((converted, area))
    }

    /// Consumes a disposable overlay through the same bounded checked integer algorithm.
    /// Original integer input remains available to every split retry, then releases before graph
    /// construction. Graph storage drops before the existing integer-to-float readback, which
    /// uses the unchanged adapter. Callers needing later refinement keep the borrowed API.
    /// # Errors
    /// Returns unchanged checked failures; cleanup must remain disabled.
    pub fn into_overlay_checked(
        self,
        overlay_rule: OverlayRule,
        fill_rule: FillRule,
        control: &mut crate::core::checked::CheckedOverlayControl<'_>,
    ) -> Result<(Shapes<P>, u128), crate::core::checked::CheckedOverlayError> {
        if self.clean_result {
            return Err(crate::core::checked::CheckedOverlayError::UncertifiedCleanup);
        }
        let Self {
            overlay, adapter, ..
        } = self;
        let result = overlay.into_overlay_checked(overlay_rule, fill_rule, control)?;
        let shapes = result.shapes.to_float(&adapter);
        Ok((shapes, result.doubled_area))
    }

    /// Executes bounded checked i64 splitting and converts the accepted integer result.
    /// The certificate is relative to integer input; float conversion and extraction remain
    /// synchronous upstream phases. Cleanup is rejected because it is not certified here.
    ///
    /// # Errors
    /// Returns checked split failures; this opt-in API requires clean_result=false.
    pub fn overlay_checked(
        &mut self,
        overlay_rule: OverlayRule,
        fill_rule: FillRule,
        control: &mut crate::core::checked::CheckedOverlayControl<'_>,
    ) -> Result<(Shapes<P>, u128), crate::core::checked::CheckedOverlayError> {
        if self.clean_result {
            return Err(crate::core::checked::CheckedOverlayError::UncertifiedCleanup);
        }
        let result = self
            .overlay
            .overlay_checked(overlay_rule, fill_rule, control)?;
        let shapes = result.shapes.to_float(&self.adapter);
        Ok((shapes, result.doubled_area))
    }
}

#[cfg(test)]
mod checked_refinement_tests {
    use super::*;
    use crate::core::checked::CheckedOverlayControl;
    use alloc::{vec, vec::Vec};
    /// Keeps the consuming readback bit-identical to the retained checked adapter and scalar debt.
    /// The borrowed route also remains reusable for its existing explicit refinement operation.
    /// # Panics
    /// Panics if ownership changes coordinates, certificates, charged work or cleanup refusal.
    #[test]
    fn disposable_float_readback_matches_retained_bits_and_cleanup_guard() {
        let points = vec![
            [100.125, -1.5],
            [3100.25, 3.75],
            [100.125, 3.75],
            [3100.25, -1.5],
        ];
        let adapter = FloatPointAdapter::<[f64; 2], i64>::try_with_scale_conservative(
            FloatRect::new(100.0, 3101.0, -2.0, 4.0).unwrap(),
            1e12,
        )
        .unwrap();
        let mut options = OverlayOptions::<f64, i64>::default();
        options.clean_result = false;
        let mut facts = Vec::new();
        for disposable in [false, true] {
            let mut overlay = FloatOverlay::new_custom(adapter.clone(), options, Solver::AUTO, 4)
                .unsafe_add_contour(&points, ShapeType::Subject);
            let mut control = CheckedOverlayControl::new(1_000_000, &|| false);
            let (shapes, area) = if disposable {
                overlay.into_overlay_checked(OverlayRule::Subject, FillRule::EvenOdd, &mut control)
            } else {
                overlay.overlay_checked(OverlayRule::Subject, FillRule::EvenOdd, &mut control)
            }
            .unwrap();
            let bits = shapes
                .iter()
                .map(|shape| {
                    shape
                        .iter()
                        .map(|contour| {
                            contour
                                .iter()
                                .map(|point| [point[0].to_bits(), point[1].to_bits()])
                                .collect::<Vec<_>>()
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            facts.push((
                bits,
                area,
                control.operations(),
                control.attempts(),
                control.split_rounds(),
            ));
        }
        assert_eq!(facts[0], facts[1]);
        options.clean_result = true;
        let overlay = FloatOverlay::new_custom(adapter, options, Solver::AUTO, 4)
            .unsafe_add_contour(&points, ShapeType::Subject);
        assert_eq!(
            overlay.into_overlay_checked(
                OverlayRule::Subject,
                FillRule::EvenOdd,
                &mut CheckedOverlayControl::new(1_000_000, &|| false)
            ),
            Err(crate::core::checked::CheckedOverlayError::UncertifiedCleanup)
        );
    }

    /// Proves the power-of-two lift preserves endpoint readback bits above the former64-lift mantissa bound.
    /// Exact integer casts, unchanged origin and reciprocal binary scaling retain the original affine map.
    /// # Panics
    /// Panics if valid factor4 coordinates or original endpoints change through the optional route.
    #[test]
    fn refined_float_endpoint_readback_keeps_common_origin_and_bits() {
        let rect = FloatRect::new(100.0, 3100.0, -1000.0, 1000.0).unwrap();
        let adapter =
            FloatPointAdapter::<[f64; 2], i64>::try_with_scale_conservative(rect, 1e12).unwrap();
        let points = vec![[100.0, -1.0], [3100.0, -1.0], [3100.0, 1.0], [100.0, 1.0]];
        let mut options = OverlayOptions::default();
        options.clean_result = false;
        let mut overlay = FloatOverlay::new_custom(adapter.clone(), options, Solver::AUTO, 4)
            .unsafe_add_contour(&points, ShapeType::Subject);
        let coarse = overlay
            .overlay_checked(
                OverlayRule::Subject,
                FillRule::NonZero,
                &mut CheckedOverlayControl::new(100_000, &|| false),
            )
            .unwrap()
            .0;
        let fine = overlay
            .overlay_checked_refined(
                OverlayRule::Subject,
                FillRule::NonZero,
                &mut CheckedOverlayControl::new(100_000, &|| false),
            )
            .unwrap()
            .unwrap()
            .0;
        let bits = |shapes: &Shapes<[f64; 2]>| {
            let mut points = shapes
                .iter()
                .flatten()
                .flatten()
                .map(|p| [p[0].to_bits(), p[1].to_bits()])
                .collect::<Vec<_>>();
            points.sort();
            points
        };
        assert_eq!(bits(&coarse), bits(&fine));
        let integer = adapter.float_to_int(&points[0]);
        assert!(integer.x.unsigned_abs() * 64 > (1_u64 << 53));
        assert!(integer.x.unsigned_abs() * 4 <= (1_u64 << 53));
    }
}
