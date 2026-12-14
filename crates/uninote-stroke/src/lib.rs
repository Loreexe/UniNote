pub mod filter;
pub mod geometry;
pub mod palm;
pub mod pipeline;
pub mod recorder;
pub mod selection;
pub mod shape;
pub mod slice;
pub mod types;

pub use filter::{OneEuroConfig, OneEuroPointFilter, OneEuroScalar};
pub use geometry::{
    catmull_rom_to_bezier, compute_width, distance, dot_max_travel, is_discrete_dot,
    sample_catmull_rom_spline, CubicBezierSegment,
};
pub use palm::{
    InputDisposition, PalmRejectionEngine, PalmState, TouchMode, DRAWING_TIMEOUT_NS,
    PROXIMITY_TIMEOUT_NS,
};
pub use pipeline::{StrokeBuilder, StrokeConfig, DEFAULT_ANTI_HOVER_BLIP_THRESHOLD};
pub use recorder::RecordedSession;
pub use selection::{
    is_stroke_selected_by_lasso, is_stroke_selected_by_rect, point_in_polygon, AsStrokeRef,
    SelectionEngine, SelectionMode,
};
pub use shape::{recognize_shape, snap_line_orthogonal};
pub use slice::{
    extract_bezier_subsegment, find_bezier_circle_intersections, reconstruct_sub_stroke,
    slice_stroke_with_circle, subdivide_cubic_bezier,
};
pub use types::{
    DeviceKind, InputPhase, InputSample, PipelineMode, Rect, Stroke, StrokePoint, StrokeStyle,
};
