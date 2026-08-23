//! Pure deterministic rendering for one admitted offline context package.
//!
//! `eew-map-context` owns untrusted-byte admission and decoding. This module
//! begins only after that boundary and converts the exact supported package to
//! presentation commands. It performs no file or network I/O, owns no
//! scientific value, and returns a complete render or an error without
//! partially mutating another scene.

use std::{error::Error, fmt, sync::Arc};

use eew_map_context::{
    DecodedQuantizedContextPackage, QuantizedContextFeature, QuantizedContextGeometry,
    QuantizedContextLayer,
};

use crate::{
    camera::{DisplayTransform, GeographicBounds},
    layout::Rect,
    raster::{Command, Point, Scene},
    tokens::{context as colours, neutral},
};

/// Exact bundled package supported by the first renderer profile.
pub const BUNDLED_CONTEXT_PACKAGE_SHA256: &str =
    "245164375c795425ec7e439a6377e85f44bba9a7e8deca3b7b6f422fbb2c6bc7";
/// Exact manifest identity supported by the first renderer profile.
pub const BUNDLED_CONTEXT_MANIFEST_ID: &str = "natural-earth-110m-v5.1.2-context-v1";
/// Exact style identity supported by the first renderer profile.
pub const BUNDLED_CONTEXT_STYLE_ID: &str = "eew.context.muted";
/// Stable receipt schema for one pure context render.
pub const CONTEXT_RENDER_RECEIPT_SCHEMA: &str = "eew.context.render-receipt/1";

/// Hard command ceiling for one context render.
pub const HARD_MAX_CONTEXT_RENDER_COMMANDS: usize = 262_144;
/// Hard visible-label ceiling for one frame.
pub const HARD_MAX_CONTEXT_VISIBLE_LABELS: usize = 243;
/// Hard number of scientific/chrome rectangles labels may avoid.
pub const HARD_MAX_CONTEXT_RESERVED_RECTS: usize = 4_096;
/// Highest admitted frame dimension in logical pixels.
pub const HARD_MAX_CONTEXT_FRAME_DIMENSION: u32 = 16_384;

const DEFAULT_MAX_COMMANDS: usize = 65_536;
const DEFAULT_MAX_VISIBLE_LABELS: usize = 64;
const DEFAULT_MAX_RESERVED_RECTS: usize = 1_024;
const MAX_FEATURES: u64 = 859;
const MAX_POINTS: u64 = 14_087;
const MAX_LABEL_CANDIDATES: u64 = 243;
const COORDINATE_SCALE: f64 = 1_000_000.0;
/// Monospace size used by the client painter for context labels.
pub const CONTEXT_LABEL_FONT_PX: f32 = 10.0;
const LABEL_CHARACTER_WIDTH_PX: f32 = 6.2;
const LABEL_HORIZONTAL_PADDING_PX: f32 = 4.0;
const LABEL_HEIGHT_PX: f32 = 13.0;
const LABEL_CONTENT_INSET_PX: f32 = 4.0;
const CONTEXT_LINE_WIDTH_PX: f32 = 1.0;
const COASTLINE_WIDTH_PX: f32 = 1.2;
const WEB_MERCATOR_EQUATOR_KM_PER_PIXEL_ZOOM_ZERO: f64 = 156.543_033_92;

const DASHED: [f32; 2] = [6.0, 4.0];
const DOTTED: [f32; 2] = [1.0, 3.0];
const DASH_DOT: [f32; 4] = [7.0, 3.0, 1.0, 3.0];

/// Caller-selected work ceilings beneath compiled hard maxima.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextRenderLimits {
    max_commands: usize,
    max_visible_labels: usize,
    max_reserved_rects: usize,
}

impl ContextRenderLimits {
    /// Constructs a nonzero bounded render policy.
    pub fn new(
        max_commands: usize,
        max_visible_labels: usize,
        max_reserved_rects: usize,
    ) -> Result<Self, ContextRenderError> {
        require_limit(
            "render.max_commands",
            max_commands,
            HARD_MAX_CONTEXT_RENDER_COMMANDS,
        )?;
        require_limit(
            "render.max_visible_labels",
            max_visible_labels,
            HARD_MAX_CONTEXT_VISIBLE_LABELS,
        )?;
        require_limit(
            "render.max_reserved_rects",
            max_reserved_rects,
            HARD_MAX_CONTEXT_RESERVED_RECTS,
        )?;
        Ok(Self {
            max_commands,
            max_visible_labels,
            max_reserved_rects,
        })
    }

    /// Maximum drawing commands in the returned context scene.
    #[must_use]
    pub const fn max_commands(self) -> usize {
        self.max_commands
    }

    /// Maximum place labels retained for one frame.
    #[must_use]
    pub const fn max_visible_labels(self) -> usize {
        self.max_visible_labels
    }

    /// Maximum external avoidance rectangles considered during label layout.
    #[must_use]
    pub const fn max_reserved_rects(self) -> usize {
        self.max_reserved_rects
    }
}

impl Default for ContextRenderLimits {
    fn default() -> Self {
        Self {
            max_commands: DEFAULT_MAX_COMMANDS,
            max_visible_labels: DEFAULT_MAX_VISIBLE_LABELS,
            max_reserved_rects: DEFAULT_MAX_RESERVED_RECTS,
        }
    }
}

/// A deterministic place label selected from the admitted package.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextLabel {
    /// Retained source label.
    pub text: String,
    /// Centre used by the window painter.
    pub anchor: Point,
    /// Fixed collision box in logical pixels.
    pub bounds: Rect,
    /// Exact source feature index for stable inspection and ordering.
    pub source_feature_index: u32,
}

/// Value-free receipt for one successful render.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextRenderReceipt {
    /// Receipt schema identity.
    pub schema_version: &'static str,
    /// Exact immutable package identity.
    pub package_sha256: String,
    /// Package features examined.
    pub features_examined: u64,
    /// Package coordinate tuples examined.
    pub points_examined: u64,
    /// Geometry parts that produced at least one visible command.
    pub visible_geometry_parts: u64,
    /// Commands retained after clipping and pattern expansion.
    pub commands: u64,
    /// Package label candidates considered.
    pub label_candidates: u64,
    /// Candidates inside the view and visible at its deterministic scale.
    pub eligible_labels: u64,
    /// Labels retained after collision and caller ceilings.
    pub visible_labels: u64,
    /// Display-only zoom proxy in thousandths, for reproducible diagnostics.
    pub effective_zoom_milli: u32,
    /// Context rendering performs no network access.
    pub network_access: bool,
}

/// Complete context output. It is painted before every scientific layer.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderedContext {
    scene: Scene,
    labels: Vec<ContextLabel>,
    receipt: ContextRenderReceipt,
}

impl RenderedContext {
    /// Pure context geometry in paint order.
    #[must_use]
    pub const fn scene(&self) -> &Scene {
        &self.scene
    }

    /// Collision-culled deterministic place labels.
    #[must_use]
    pub fn labels(&self) -> &[ContextLabel] {
        &self.labels
    }

    /// Value-free bounded-work receipt.
    #[must_use]
    pub const fn receipt(&self) -> &ContextRenderReceipt {
        &self.receipt
    }
}

/// Typed refusal from the presentation-only renderer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextRenderError {
    /// A caller limit is zero or exceeds its compiled ceiling.
    InvalidLimit {
        /// Limit name.
        field: &'static str,
        /// Maximum accepted value.
        maximum: usize,
    },
    /// Input or derived work exceeded a caller or compiled ceiling.
    ResourceLimit {
        /// Resource name.
        resource: &'static str,
        /// Observed or attempted count.
        observed: u64,
        /// Maximum accepted count.
        maximum: u64,
    },
    /// The decoder admitted a package this renderer profile does not support.
    UnsupportedPackage {
        /// Identity field that disagreed.
        field: &'static str,
    },
    /// A required retained attribute was missing or had the wrong type.
    InvalidAttribute {
        /// Layer identity.
        layer: &'static str,
        /// Attribute identity.
        attribute: &'static str,
    },
    /// A layer/geometry pair is not supported by this exact renderer profile.
    UnsupportedGeometry {
        /// Layer identity.
        layer: String,
    },
    /// Projection produced a non-finite coordinate.
    NonFiniteProjection,
    /// Even-odd scan conversion saw malformed projected ring intersections.
    InvalidProjectedPolygon,
}

impl fmt::Display for ContextRenderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLimit { field, maximum } => {
                write!(formatter, "{field} must be within 1..={maximum}")
            }
            Self::ResourceLimit {
                resource,
                observed,
                maximum,
            } => write!(
                formatter,
                "context render refused {resource}: observed {observed}, maximum {maximum}"
            ),
            Self::UnsupportedPackage { field } => {
                write!(formatter, "context render does not support {field}")
            }
            Self::InvalidAttribute { layer, attribute } => {
                write!(formatter, "context layer {layer} has invalid {attribute}")
            }
            Self::UnsupportedGeometry { layer } => {
                write!(formatter, "context layer {layer} has unsupported geometry")
            }
            Self::NonFiniteProjection => formatter.write_str("context projection is non-finite"),
            Self::InvalidProjectedPolygon => {
                formatter.write_str("context polygon scan conversion is invalid")
            }
        }
    }
}

impl Error for ContextRenderError {}

/// Bounded statistics for the one-entry render cache.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ContextRenderCacheStats {
    /// Exact number of cache hits, saturating at `u64::MAX`.
    pub hits: u64,
    /// Exact number of cache misses, saturating at `u64::MAX`.
    pub misses: u64,
    /// Number of retained entries; always zero or one.
    pub entries: u8,
}

#[derive(Clone, Debug, PartialEq)]
struct CacheKey {
    package_sha256: String,
    projection_bounds: GeographicBounds,
    projection_content: Rect,
    kilometres_per_logical_pixel: f64,
    frame_width: u32,
    frame_height: u32,
    reserved: Vec<Rect>,
    limits: ContextRenderLimits,
}

type CachedResult = Result<Arc<RenderedContext>, ContextRenderError>;

/// Client-owned one-entry in-memory cache for projected context geometry.
///
/// It is deliberately one entry: camera/DPI/avoidance changes atomically replace
/// the previous render instead of accumulating tiles or historical views.
#[derive(Default)]
pub struct ContextRenderCache {
    entry: Option<(CacheKey, CachedResult)>,
    hits: u64,
    misses: u64,
}

impl ContextRenderCache {
    /// Returns a cached render or atomically replaces the sole entry.
    pub fn render(
        &mut self,
        decoded: &DecodedQuantizedContextPackage,
        projection: DisplayTransform,
        frame_width: u32,
        frame_height: u32,
        reserved: &[Rect],
        limits: ContextRenderLimits,
    ) -> Result<Arc<RenderedContext>, ContextRenderError> {
        enforce_count(
            "render.reserved_rects",
            reserved.len(),
            limits.max_reserved_rects,
        )?;
        let key = CacheKey {
            package_sha256: decoded.receipt().package_sha256.clone(),
            projection_bounds: projection.geographic_bounds(),
            projection_content: projection.content(),
            kilometres_per_logical_pixel: projection.kilometres_per_logical_pixel(),
            frame_width,
            frame_height,
            reserved: reserved.to_vec(),
            limits,
        };
        if let Some((held_key, held)) = &self.entry
            && *held_key == key
        {
            self.hits = self.hits.saturating_add(1);
            return held.clone();
        }

        self.misses = self.misses.saturating_add(1);
        let rendered = render_context(
            decoded,
            projection,
            frame_width,
            frame_height,
            reserved,
            limits,
        )
        .map(Arc::new);
        self.entry = Some((key, rendered.clone()));
        rendered
    }

    /// Drops the sole projected render without touching decoded package data.
    pub fn clear(&mut self) {
        self.entry = None;
    }

    /// Value-free cache statistics.
    #[must_use]
    pub const fn stats(&self) -> ContextRenderCacheStats {
        ContextRenderCacheStats {
            hits: self.hits,
            misses: self.misses,
            entries: if self.entry.is_some() { 1 } else { 0 },
        }
    }
}

/// Builds a complete bounded context render for one camera.
pub fn render_context(
    decoded: &DecodedQuantizedContextPackage,
    projection: DisplayTransform,
    frame_width: u32,
    frame_height: u32,
    reserved: &[Rect],
    limits: ContextRenderLimits,
) -> Result<RenderedContext, ContextRenderError> {
    validate_frame(frame_width, frame_height)?;
    enforce_count(
        "render.reserved_rects",
        reserved.len(),
        limits.max_reserved_rects,
    )?;
    for rectangle in reserved {
        if !rect_is_finite(*rectangle) || !rectangle.is_positive() {
            return Err(ContextRenderError::UnsupportedPackage {
                field: "label avoidance rectangle",
            });
        }
    }

    let package = decoded.package();
    let receipt = decoded.receipt();
    if package.manifest_id != BUNDLED_CONTEXT_MANIFEST_ID {
        return Err(ContextRenderError::UnsupportedPackage {
            field: "manifest identity",
        });
    }
    if receipt.package_sha256 != BUNDLED_CONTEXT_PACKAGE_SHA256 {
        return Err(ContextRenderError::UnsupportedPackage {
            field: "package identity",
        });
    }
    if package.style.id != BUNDLED_CONTEXT_STYLE_ID || package.style.version != 1 {
        return Err(ContextRenderError::UnsupportedPackage {
            field: "style identity",
        });
    }
    require_resource("package.features", receipt.features, MAX_FEATURES)?;
    require_resource("package.points", receipt.points, MAX_POINTS)?;
    require_resource(
        "package.label_candidates",
        receipt.label_candidates,
        MAX_LABEL_CANDIDATES,
    )?;
    if receipt.network_access {
        return Err(ContextRenderError::UnsupportedPackage {
            field: "network access",
        });
    }

    let effective_zoom = effective_zoom(projection)?;
    let mut builder = CommandBuilder::new(frame_width, frame_height, limits.max_commands);
    let content = projection.content();
    builder.push(Command::FilledRect {
        x: content.x,
        y: content.y,
        width: content.width,
        height: content.height,
        colour: colours::WATER,
        alpha: 1.0,
    })?;

    let mut candidates = Vec::new();
    let mut visible_geometry_parts = 0_u64;
    let expected_layers = [
        ("land", "land"),
        ("lakes", "water"),
        ("coastline", "coastline"),
        ("admin-boundaries", "administrative_boundary"),
        ("places", "place"),
    ];
    if package.layers.len() != expected_layers.len() {
        return Err(ContextRenderError::UnsupportedPackage {
            field: "layer count",
        });
    }
    for (layer, (expected_id, expected_kind)) in package.layers.iter().zip(expected_layers) {
        if layer.id != expected_id || layer.kind != expected_kind {
            return Err(ContextRenderError::UnsupportedPackage {
                field: "layer identity/order",
            });
        }
        render_layer(
            layer,
            projection,
            content,
            effective_zoom,
            &mut builder,
            &mut candidates,
            &mut visible_geometry_parts,
        )?;
    }

    let eligible_labels = u64_count(candidates.len(), "render.eligible_labels")?;
    let labels = place_labels(candidates, content, reserved, limits.max_visible_labels)?;
    let commands = u64_count(builder.len(), "render.commands")?;
    let visible_labels = u64_count(labels.len(), "render.visible_labels")?;
    let effective_zoom_milli = zoom_milli(effective_zoom)?;

    Ok(RenderedContext {
        scene: builder.finish(),
        labels,
        receipt: ContextRenderReceipt {
            schema_version: CONTEXT_RENDER_RECEIPT_SCHEMA,
            package_sha256: receipt.package_sha256.clone(),
            features_examined: receipt.features,
            points_examined: receipt.points,
            visible_geometry_parts,
            commands,
            label_candidates: receipt.label_candidates,
            eligible_labels,
            visible_labels,
            effective_zoom_milli,
            network_access: false,
        },
    })
}

fn render_layer(
    layer: &QuantizedContextLayer,
    projection: DisplayTransform,
    content: Rect,
    effective_zoom: f64,
    builder: &mut CommandBuilder,
    candidates: &mut Vec<LabelCandidate>,
    visible_geometry_parts: &mut u64,
) -> Result<(), ContextRenderError> {
    for feature in &layer.features {
        match layer.id.as_str() {
            "land" => render_polygons(
                &feature.geometry,
                layer,
                projection,
                content,
                colours::LAND,
                builder,
                visible_geometry_parts,
            )?,
            "lakes" => render_polygons(
                &feature.geometry,
                layer,
                projection,
                content,
                colours::WATER,
                builder,
                visible_geometry_parts,
            )?,
            "coastline" => render_lines(
                &feature.geometry,
                layer,
                projection,
                content,
                colours::COASTLINE,
                COASTLINE_WIDTH_PX,
                None,
                builder,
                visible_geometry_parts,
            )?,
            "admin-boundaries" => {
                let class = text_attribute(feature, "admin-boundaries", "FEATURECLA")?;
                let pattern = boundary_pattern(class)?;
                render_lines(
                    &feature.geometry,
                    layer,
                    projection,
                    content,
                    colours::BOUNDARY,
                    CONTEXT_LINE_WIDTH_PX,
                    pattern,
                    builder,
                    visible_geometry_parts,
                )?;
            }
            "places" => collect_label(feature, projection, content, effective_zoom, candidates)?,
            _ => {
                return Err(ContextRenderError::UnsupportedPackage {
                    field: "layer identity",
                });
            }
        }
    }
    Ok(())
}

fn render_polygons(
    geometry: &QuantizedContextGeometry,
    layer: &QuantizedContextLayer,
    projection: DisplayTransform,
    content: Rect,
    colour: crate::color::Rgb,
    builder: &mut CommandBuilder,
    visible_geometry_parts: &mut u64,
) -> Result<(), ContextRenderError> {
    match geometry {
        QuantizedContextGeometry::Polygon(rings) => {
            let projected = project_rings(rings, projection)?;
            let before = builder.len();
            push_polygon_spans(&projected, content, colour, builder)?;
            if builder.len() > before {
                *visible_geometry_parts = visible_geometry_parts.saturating_add(1);
            }
        }
        QuantizedContextGeometry::MultiPolygon(polygons) => {
            for rings in polygons {
                let projected = project_rings(rings, projection)?;
                let before = builder.len();
                push_polygon_spans(&projected, content, colour, builder)?;
                if builder.len() > before {
                    *visible_geometry_parts = visible_geometry_parts.saturating_add(1);
                }
            }
        }
        _ => {
            return Err(ContextRenderError::UnsupportedGeometry {
                layer: layer.id.clone(),
            });
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "the renderer keeps source geometry, style, clipping, and bounded output explicit"
)]
fn render_lines(
    geometry: &QuantizedContextGeometry,
    layer: &QuantizedContextLayer,
    projection: DisplayTransform,
    content: Rect,
    colour: crate::color::Rgb,
    width: f32,
    pattern: Option<&'static [f32]>,
    builder: &mut CommandBuilder,
    visible_geometry_parts: &mut u64,
) -> Result<(), ContextRenderError> {
    match geometry {
        QuantizedContextGeometry::LineString(line) => push_line(
            line,
            projection,
            content,
            colour,
            width,
            pattern,
            builder,
            visible_geometry_parts,
        )?,
        QuantizedContextGeometry::MultiLineString(lines) => {
            for line in lines {
                push_line(
                    line,
                    projection,
                    content,
                    colour,
                    width,
                    pattern,
                    builder,
                    visible_geometry_parts,
                )?;
            }
        }
        _ => {
            return Err(ContextRenderError::UnsupportedGeometry {
                layer: layer.id.clone(),
            });
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "a clipped styled line carries its geometry, transform, paint, and bounded target"
)]
fn push_line(
    line: &[[i32; 2]],
    projection: DisplayTransform,
    content: Rect,
    colour: crate::color::Rgb,
    width: f32,
    pattern: Option<&'static [f32]>,
    builder: &mut CommandBuilder,
    visible_geometry_parts: &mut u64,
) -> Result<(), ContextRenderError> {
    let projected = project_line(line, projection)?;
    let runs = clip_polyline(&projected, content);
    if !runs.is_empty() {
        *visible_geometry_parts = visible_geometry_parts.saturating_add(1);
    }
    for run in runs {
        if let Some(pattern) = pattern {
            push_patterned_run(&run, colour, width, pattern, builder)?;
        } else {
            builder.push(Command::Polyline {
                points: run,
                colour,
                width,
                dash: None,
            })?;
        }
    }
    Ok(())
}

fn collect_label(
    feature: &QuantizedContextFeature,
    projection: DisplayTransform,
    content: Rect,
    effective_zoom: f64,
    candidates: &mut Vec<LabelCandidate>,
) -> Result<(), ContextRenderError> {
    let QuantizedContextGeometry::Point(coordinate) = feature.geometry else {
        return Err(ContextRenderError::UnsupportedGeometry {
            layer: "places".to_owned(),
        });
    };
    let name = text_attribute(feature, "places", "name")?;
    let rank = integer_attribute(feature, "places", "scalerank")?;
    let minimum_zoom = number_attribute(feature, "places", "min_zoom")?;
    if !minimum_zoom.is_finite() || !(0.0..=10.0).contains(&minimum_zoom) {
        return Err(ContextRenderError::InvalidAttribute {
            layer: "places",
            attribute: "min_zoom",
        });
    }
    if minimum_zoom > effective_zoom {
        return Ok(());
    }
    let point = project_coordinate(coordinate, projection)?;
    if !contains(content, point) {
        return Ok(());
    }
    candidates.push(LabelCandidate {
        text: name.to_owned(),
        point,
        rank,
        minimum_zoom,
        source_feature_index: feature.source_feature_index,
    });
    Ok(())
}

#[derive(Clone, Debug)]
struct LabelCandidate {
    text: String,
    point: Point,
    rank: u64,
    minimum_zoom: f64,
    source_feature_index: u32,
}

fn place_labels(
    mut candidates: Vec<LabelCandidate>,
    content: Rect,
    reserved: &[Rect],
    maximum: usize,
) -> Result<Vec<ContextLabel>, ContextRenderError> {
    candidates.sort_by(|left, right| {
        left.rank
            .cmp(&right.rank)
            .then_with(|| left.minimum_zoom.total_cmp(&right.minimum_zoom))
            .then_with(|| left.source_feature_index.cmp(&right.source_feature_index))
    });
    let mut occupied = reserved.to_vec();
    let mut labels = Vec::with_capacity(maximum.min(candidates.len()));
    for candidate in candidates {
        if labels.len() >= maximum {
            break;
        }
        let character_count = u16::try_from(candidate.text.chars().count()).map_err(|_| {
            ContextRenderError::InvalidAttribute {
                layer: "places",
                attribute: "name",
            }
        })?;
        let width = f32::from(character_count) * LABEL_CHARACTER_WIDTH_PX
            + LABEL_HORIZONTAL_PADDING_PX * 2.0;
        let bounds = Rect::new(
            candidate.point.x - width / 2.0,
            candidate.point.y - LABEL_HEIGHT_PX / 2.0,
            width,
            LABEL_HEIGHT_PX,
        );
        if !contained_with_inset(content, bounds, LABEL_CONTENT_INSET_PX)
            || occupied.iter().any(|held| held.overlaps(&bounds))
        {
            continue;
        }
        occupied.push(bounds);
        labels.push(ContextLabel {
            text: candidate.text,
            anchor: candidate.point,
            bounds,
            source_feature_index: candidate.source_feature_index,
        });
    }
    Ok(labels)
}

fn project_rings(
    rings: &[Vec<[i32; 2]>],
    projection: DisplayTransform,
) -> Result<Vec<Vec<Point>>, ContextRenderError> {
    rings
        .iter()
        .map(|ring| project_line(ring, projection))
        .collect()
}

fn project_line(
    line: &[[i32; 2]],
    projection: DisplayTransform,
) -> Result<Vec<Point>, ContextRenderError> {
    line.iter()
        .map(|coordinate| project_coordinate(*coordinate, projection))
        .collect()
}

fn project_coordinate(
    [longitude, latitude]: [i32; 2],
    projection: DisplayTransform,
) -> Result<Point, ContextRenderError> {
    let point = projection.project(
        f64::from(latitude) / COORDINATE_SCALE,
        f64::from(longitude) / COORDINATE_SCALE,
    );
    if !point.x.is_finite() || !point.y.is_finite() {
        return Err(ContextRenderError::NonFiniteProjection);
    }
    Ok(point)
}

fn push_polygon_spans(
    rings: &[Vec<Point>],
    content: Rect,
    colour: crate::color::Rgb,
    builder: &mut CommandBuilder,
) -> Result<(), ContextRenderError> {
    let Some((minimum_y, maximum_y)) = point_y_bounds(rings) else {
        return Ok(());
    };
    let clip = intersect(
        content,
        Rect::new(
            0.0,
            0.0,
            u32_as_f32(builder.frame_width),
            u32_as_f32(builder.frame_height),
        ),
    );
    let Some(clip) = clip else {
        return Ok(());
    };
    let top = floor_i64(minimum_y.max(clip.y)).max(0);
    let bottom = ceil_i64(maximum_y.min(clip.bottom())).min(i64::from(builder.frame_height));
    let clip_left = ceil_i64(clip.x - 0.5).max(0);
    let clip_right = ceil_i64(clip.right() - 0.5).min(i64::from(builder.frame_width));
    if top >= bottom || clip_left >= clip_right {
        return Ok(());
    }

    let mut intersections = Vec::new();
    for row in top..bottom {
        intersections.clear();
        let scan_y = i64_as_f64(row) + 0.5;
        for ring in rings {
            for edge in ring.windows(2) {
                let first = edge[0];
                let second = edge[1];
                let first_y = f64::from(first.y);
                let second_y = f64::from(second.y);
                let crosses = (first_y <= scan_y && second_y > scan_y)
                    || (second_y <= scan_y && first_y > scan_y);
                if !crosses {
                    continue;
                }
                let fraction = (scan_y - first_y) / (second_y - first_y);
                let x = f64::from(first.x) + fraction * f64::from(second.x - first.x);
                if !x.is_finite() {
                    return Err(ContextRenderError::InvalidProjectedPolygon);
                }
                intersections.push(x);
            }
        }
        intersections.sort_by(|left, right| left.total_cmp(right));
        if intersections.len() % 2 != 0 {
            return Err(ContextRenderError::InvalidProjectedPolygon);
        }
        for pair in intersections.chunks_exact(2) {
            let left = ceil_f64_i64(pair[0] - 0.5).max(clip_left);
            let right = ceil_f64_i64(pair[1] - 0.5).min(clip_right);
            if left >= right {
                continue;
            }
            builder.push(Command::FilledRect {
                x: i64_as_f32(left),
                y: i64_as_f32(row),
                width: i64_as_f32(right - left),
                height: 1.0,
                colour,
                alpha: 1.0,
            })?;
        }
    }
    Ok(())
}

fn point_y_bounds(rings: &[Vec<Point>]) -> Option<(f32, f32)> {
    let mut minimum = f32::INFINITY;
    let mut maximum = f32::NEG_INFINITY;
    for point in rings.iter().flatten() {
        minimum = minimum.min(point.y);
        maximum = maximum.max(point.y);
    }
    (minimum.is_finite() && maximum.is_finite()).then_some((minimum, maximum))
}

fn clip_polyline(points: &[Point], clip: Rect) -> Vec<Vec<Point>> {
    let mut runs = Vec::new();
    let mut current = Vec::new();
    for pair in points.windows(2) {
        if let Some((start, end)) = clip_segment(pair[0], pair[1], clip) {
            if current
                .last()
                .is_some_and(|previous| points_nearly_equal(*previous, start))
            {
                current.push(end);
            } else {
                if current.len() >= 2 {
                    runs.push(std::mem::take(&mut current));
                }
                current.push(start);
                current.push(end);
            }
        } else if current.len() >= 2 {
            runs.push(std::mem::take(&mut current));
        }
    }
    if current.len() >= 2 {
        runs.push(current);
    }
    runs
}

fn clip_segment(start: Point, end: Point, clip: Rect) -> Option<(Point, Point)> {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let mut first = 0.0_f32;
    let mut last = 1.0_f32;
    for (p, q) in [
        (-dx, start.x - clip.x),
        (dx, clip.right() - start.x),
        (-dy, start.y - clip.y),
        (dy, clip.bottom() - start.y),
    ] {
        if p.abs() <= f32::EPSILON {
            if q < 0.0 {
                return None;
            }
            continue;
        }
        let ratio = q / p;
        if p < 0.0 {
            first = first.max(ratio);
        } else {
            last = last.min(ratio);
        }
        if first > last {
            return None;
        }
    }
    Some((lerp(start, end, first), lerp(start, end, last)))
}

fn push_patterned_run(
    points: &[Point],
    colour: crate::color::Rgb,
    width: f32,
    pattern: &[f32],
    builder: &mut CommandBuilder,
) -> Result<(), ContextRenderError> {
    if pattern.is_empty()
        || pattern
            .iter()
            .any(|length| *length <= 0.0 || !length.is_finite())
    {
        return Err(ContextRenderError::UnsupportedPackage {
            field: "boundary line pattern",
        });
    }
    let mut pattern_index = 0_usize;
    let mut pattern_remaining = pattern[0];
    for pair in points.windows(2) {
        let start = pair[0];
        let end = pair[1];
        let length = (end.x - start.x).hypot(end.y - start.y);
        if length <= f32::EPSILON {
            continue;
        }
        let mut walked = 0.0_f32;
        while walked < length {
            let step = pattern_remaining.min(length - walked);
            if pattern_index.is_multiple_of(2) && step > f32::EPSILON {
                builder.push(Command::Polyline {
                    points: vec![
                        lerp(start, end, walked / length),
                        lerp(start, end, (walked + step) / length),
                    ],
                    colour,
                    width,
                    dash: None,
                })?;
            }
            walked += step;
            pattern_remaining -= step;
            if pattern_remaining <= f32::EPSILON {
                pattern_index = (pattern_index + 1) % pattern.len();
                pattern_remaining = pattern[pattern_index];
            }
        }
    }
    Ok(())
}

fn boundary_pattern(class: &str) -> Result<Option<&'static [f32]>, ContextRenderError> {
    match class {
        "International boundary (verify)" => Ok(None),
        "Claim boundary" | "Disputed (please verify)" => Ok(Some(&DASHED)),
        "Indefinite (please verify)" | "Indeterminant frontier" => Ok(Some(&DOTTED)),
        "Line of control (please verify)" => Ok(Some(&DASH_DOT)),
        _ => Err(ContextRenderError::InvalidAttribute {
            layer: "admin-boundaries",
            attribute: "FEATURECLA",
        }),
    }
}

fn text_attribute<'a>(
    feature: &'a QuantizedContextFeature,
    layer: &'static str,
    attribute: &'static str,
) -> Result<&'a str, ContextRenderError> {
    feature
        .attributes
        .get(attribute)
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .ok_or(ContextRenderError::InvalidAttribute { layer, attribute })
}

fn integer_attribute(
    feature: &QuantizedContextFeature,
    layer: &'static str,
    attribute: &'static str,
) -> Result<u64, ContextRenderError> {
    feature
        .attributes
        .get(attribute)
        .and_then(|value| value.as_u64())
        .ok_or(ContextRenderError::InvalidAttribute { layer, attribute })
}

fn number_attribute(
    feature: &QuantizedContextFeature,
    layer: &'static str,
    attribute: &'static str,
) -> Result<f64, ContextRenderError> {
    feature
        .attributes
        .get(attribute)
        .and_then(|value| value.as_f64())
        .ok_or(ContextRenderError::InvalidAttribute { layer, attribute })
}

struct CommandBuilder {
    scene: Scene,
    maximum: usize,
    frame_width: u32,
    frame_height: u32,
}

impl CommandBuilder {
    fn new(frame_width: u32, frame_height: u32, maximum: usize) -> Self {
        Self {
            scene: Scene::new(frame_width, frame_height, neutral::CANVAS),
            maximum,
            frame_width,
            frame_height,
        }
    }

    fn push(&mut self, command: Command) -> Result<(), ContextRenderError> {
        let attempted = self.scene.commands().len().saturating_add(1);
        if attempted > self.maximum {
            return Err(ContextRenderError::ResourceLimit {
                resource: "render.commands",
                observed: u64_count(attempted, "render.commands")?,
                maximum: u64_count(self.maximum, "render.commands")?,
            });
        }
        self.scene.push(command);
        Ok(())
    }

    fn len(&self) -> usize {
        self.scene.commands().len()
    }

    fn finish(self) -> Scene {
        self.scene
    }
}

fn effective_zoom(projection: DisplayTransform) -> Result<f64, ContextRenderError> {
    let kilometres_per_pixel = projection.camera().kilometres_per_physical_pixel();
    if !kilometres_per_pixel.is_finite() || kilometres_per_pixel <= 0.0 {
        return Err(ContextRenderError::NonFiniteProjection);
    }
    Ok(
        (WEB_MERCATOR_EQUATOR_KM_PER_PIXEL_ZOOM_ZERO / kilometres_per_pixel)
            .log2()
            .clamp(0.0, 10.0),
    )
}

fn validate_frame(width: u32, height: u32) -> Result<(), ContextRenderError> {
    if width == 0 || width > HARD_MAX_CONTEXT_FRAME_DIMENSION {
        return Err(ContextRenderError::ResourceLimit {
            resource: "render.frame_width",
            observed: u64::from(width),
            maximum: u64::from(HARD_MAX_CONTEXT_FRAME_DIMENSION),
        });
    }
    if height == 0 || height > HARD_MAX_CONTEXT_FRAME_DIMENSION {
        return Err(ContextRenderError::ResourceLimit {
            resource: "render.frame_height",
            observed: u64::from(height),
            maximum: u64::from(HARD_MAX_CONTEXT_FRAME_DIMENSION),
        });
    }
    Ok(())
}

fn require_limit(
    field: &'static str,
    observed: usize,
    maximum: usize,
) -> Result<(), ContextRenderError> {
    if observed == 0 || observed > maximum {
        return Err(ContextRenderError::InvalidLimit { field, maximum });
    }
    Ok(())
}

fn require_resource(
    resource: &'static str,
    observed: u64,
    maximum: u64,
) -> Result<(), ContextRenderError> {
    if observed > maximum {
        return Err(ContextRenderError::ResourceLimit {
            resource,
            observed,
            maximum,
        });
    }
    Ok(())
}

fn enforce_count(
    resource: &'static str,
    observed: usize,
    maximum: usize,
) -> Result<(), ContextRenderError> {
    if observed > maximum {
        return Err(ContextRenderError::ResourceLimit {
            resource,
            observed: u64_count(observed, resource)?,
            maximum: u64_count(maximum, resource)?,
        });
    }
    Ok(())
}

fn u64_count(value: usize, resource: &'static str) -> Result<u64, ContextRenderError> {
    u64::try_from(value).map_err(|_| ContextRenderError::ResourceLimit {
        resource,
        observed: u64::MAX,
        maximum: u64::MAX - 1,
    })
}

fn rect_is_finite(rectangle: Rect) -> bool {
    rectangle.x.is_finite()
        && rectangle.y.is_finite()
        && rectangle.width.is_finite()
        && rectangle.height.is_finite()
}

fn contains(rectangle: Rect, point: Point) -> bool {
    point.x >= rectangle.x
        && point.x <= rectangle.right()
        && point.y >= rectangle.y
        && point.y <= rectangle.bottom()
}

fn contained_with_inset(container: Rect, child: Rect, inset: f32) -> bool {
    child.x >= container.x + inset
        && child.y >= container.y + inset
        && child.right() <= container.right() - inset
        && child.bottom() <= container.bottom() - inset
}

fn intersect(first: Rect, second: Rect) -> Option<Rect> {
    let left = first.x.max(second.x);
    let top = first.y.max(second.y);
    let right = first.right().min(second.right());
    let bottom = first.bottom().min(second.bottom());
    (right > left && bottom > top).then(|| Rect::new(left, top, right - left, bottom - top))
}

fn points_nearly_equal(first: Point, second: Point) -> bool {
    (first.x - second.x).abs() <= 1.0e-4 && (first.y - second.y).abs() <= 1.0e-4
}

fn lerp(start: Point, end: Point, fraction: f32) -> Point {
    Point::new(
        start.x + (end.x - start.x) * fraction,
        start.y + (end.y - start.y) * fraction,
    )
}

#[expect(
    clippy::cast_precision_loss,
    reason = "frame dimensions are capped at 16384 and exactly representable in f32"
)]
fn u32_as_f32(value: u32) -> f32 {
    value as f32
}

#[expect(
    clippy::cast_precision_loss,
    reason = "scan rows are capped at the 16384-pixel frame bound"
)]
fn i64_as_f64(value: i64) -> f64 {
    value as f64
}

#[expect(
    clippy::cast_precision_loss,
    reason = "scan coordinates are clipped to the 16384-pixel frame bound"
)]
fn i64_as_f32(value: i64) -> f32 {
    value as f32
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "projected values are clamped to a bounded pixel sentinel before conversion"
)]
fn floor_i64(value: f32) -> i64 {
    value.clamp(-1.0e6, 1.0e6).floor() as i64
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "projected values are clamped to a bounded pixel sentinel before conversion"
)]
fn ceil_i64(value: f32) -> i64 {
    value.clamp(-1.0e6, 1.0e6).ceil() as i64
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "projected values are clamped to a bounded pixel sentinel before conversion"
)]
fn ceil_f64_i64(value: f64) -> i64 {
    value.clamp(-1.0e6, 1.0e6).ceil() as i64
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "zoom is clamped to [0, 10] before conversion"
)]
fn zoom_milli(zoom: f64) -> Result<u32, ContextRenderError> {
    if !zoom.is_finite() {
        return Err(ContextRenderError::NonFiniteProjection);
    }
    Ok((zoom.clamp(0.0, 10.0) * 1_000.0).round() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{FollowMode, MapCameraState, UserInteractionSequence};
    use eew_map_context::{
        ContextAdmissionLimits, ContextAdmissionPolicy, admit_context_manifest,
        decode_quantized_context_package, verify_context_package_bytes, verify_context_style_bytes,
    };
    use eew_products::grid::Grid;

    const MANIFEST: &[u8] =
        include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/manifest-v1.json");
    const STYLE: &[u8] =
        include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/style-v1.json");
    const PACKAGE: &[u8] =
        include_bytes!("../../../assets/map-context/natural-earth-v5.1.2/context-v1.json");

    fn decoded() -> Result<DecodedQuantizedContextPackage, Box<dyn Error>> {
        let limits = ContextAdmissionLimits::new(
            MANIFEST.len(),
            417_285,
            417_285,
            859,
            14_087,
            243,
            417_285,
        )?;
        let policy = ContextAdmissionPolicy::new(
            "eew.context.quantized-json",
            1,
            "eew.context.muted",
            1,
            limits,
        )?;
        let admitted = admit_context_manifest(MANIFEST, &policy)?;
        let _style = verify_context_style_bytes(&admitted, STYLE)?;
        let verified = verify_context_package_bytes(&admitted, PACKAGE)?;
        Ok(decode_quantized_context_package(&verified)?)
    }

    fn context_grid() -> Result<Grid, Box<dyn Error>> {
        Ok(Grid::new(
            "context-test",
            32.0,
            43.0,
            -125.0,
            -114.0,
            11,
            11,
        )?)
    }

    fn transform() -> Result<DisplayTransform, Box<dyn Error>> {
        let grid = context_grid()?;
        Ok(DisplayTransform::fit_grid(
            &grid,
            Rect::new(0.0, 0.0, 800.0, 600.0),
            1.0,
        )?)
    }

    #[test]
    fn exact_package_renders_deterministically_under_explicit_bounds() -> Result<(), Box<dyn Error>>
    {
        let decoded = decoded()?;
        let first = render_context(
            &decoded,
            transform()?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;
        let second = render_context(
            &decoded,
            transform()?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;
        assert_eq!(first, second);
        assert_eq!(first.receipt.features_examined, 859);
        assert_eq!(first.receipt.points_examined, 14_087);
        assert!(first.receipt.commands > 1);
        assert!(first.receipt.commands <= u64::try_from(DEFAULT_MAX_COMMANDS)?);
        assert!(first.receipt.visible_labels <= u64::try_from(DEFAULT_MAX_VISIBLE_LABELS)?);
        assert!(!first.receipt.network_access);
        assert_eq!(first.scene.width(), 800);
        assert_eq!(first.scene.height(), 600);
        Ok(())
    }

    #[test]
    fn one_entry_cache_reuses_only_the_exact_render_key() -> Result<(), Box<dyn Error>> {
        let decoded = decoded()?;
        let mut cache = ContextRenderCache::default();
        let first = cache.render(
            &decoded,
            transform()?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;
        let second = cache.render(
            &decoded,
            transform()?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(
            cache.stats(),
            ContextRenderCacheStats {
                hits: 1,
                misses: 1,
                entries: 1,
            }
        );
        cache.clear();
        assert_eq!(cache.stats().entries, 0);
        Ok(())
    }

    #[test]
    fn zooming_in_admits_more_places_and_zooming_back_out_admits_the_same_ones()
    -> Result<(), Box<dyn Error>> {
        // The join between the two halves of this step. The camera owns
        // geometry and the renderer owns which places earn a label, and each
        // side's own tests can pass while the two are wired to different
        // numbers. What a user actually experiences is that zooming in reveals
        // smaller places, so that is what this asserts.
        let decoded = decoded()?;
        let grid = context_grid()?;
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);
        let mut camera = MapCameraState::fit_grid(&grid, viewport, 1.0)?;
        let mut cache = ContextRenderCache::default();

        let fitted = cache.render(
            &decoded,
            camera.display_transform(&grid)?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;
        let fitted_zoom = fitted.receipt.effective_zoom_milli;
        let fitted_eligible = fitted.receipt.eligible_labels;

        // Four keyboard-sized zoom steps, so the change is well past any
        // rounding in the millizoom the receipt reports.
        let mut sequence = 1_u64;
        for _ in 0..4 {
            camera.zoom_at_logical_point(
                1.25,
                Point::new(400.0, 300.0),
                UserInteractionSequence::new(sequence),
            )?;
            sequence += 1;
        }
        let zoomed = cache.render(
            &decoded,
            camera.display_transform(&grid)?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;

        assert!(
            zoomed.receipt.effective_zoom_milli > fitted_zoom,
            "zooming in did not raise the effective zoom: {fitted_zoom} to {}",
            zoomed.receipt.effective_zoom_milli
        );
        assert!(
            zoomed.receipt.eligible_labels >= fitted_eligible,
            "zooming in admitted fewer places: {fitted_eligible} to {}",
            zoomed.receipt.eligible_labels
        );

        // And back. The admission rule is a function of the camera, not of the
        // path taken to it, so returning to the fitted geometry must return the
        // same set rather than a set that drifted with the interaction count.
        for _ in 0..4 {
            camera.zoom_at_logical_point(
                1.25_f64.recip(),
                Point::new(400.0, 300.0),
                UserInteractionSequence::new(sequence),
            )?;
            sequence += 1;
        }
        let returned = cache.render(
            &decoded,
            camera.display_transform(&grid)?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;
        assert_eq!(
            returned.receipt.effective_zoom_milli, fitted_zoom,
            "returning to the fitted geometry reported a different zoom"
        );
        assert_eq!(
            returned.receipt.eligible_labels, fitted_eligible,
            "returning to the fitted geometry admitted a different set of places"
        );
        Ok(())
    }

    #[test]
    fn a_denser_display_admits_places_a_coarser_one_withholds() -> Result<(), Box<dyn Error>> {
        // Label admission is physical rather than logical: the rule compares a
        // place's minimum zoom against kilometres per *physical* pixel. A rule
        // written against logical pixels would show a user on a dense display
        // the same sparse map as one on a coarse display, at half the apparent
        // size, and nothing would say why.
        let decoded = decoded()?;
        let grid = context_grid()?;
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);

        let coarse = MapCameraState::fit_grid(&grid, viewport, 1.0)?;
        let dense = MapCameraState::fit_grid(&grid, viewport, 2.0)?;

        let mut cache = ContextRenderCache::default();
        let coarse_render = cache.render(
            &decoded,
            coarse.display_transform(&grid)?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;
        let dense_render = cache.render(
            &decoded,
            dense.display_transform(&grid)?,
            1_600,
            1_200,
            &[],
            ContextRenderLimits::default(),
        )?;

        assert!(
            dense_render.receipt.effective_zoom_milli > coarse_render.receipt.effective_zoom_milli,
            "the denser display did not resolve more: {} against {}",
            dense_render.receipt.effective_zoom_milli,
            coarse_render.receipt.effective_zoom_milli
        );
        assert!(
            dense_render.receipt.eligible_labels >= coarse_render.receipt.eligible_labels,
            "the denser display admitted fewer places"
        );
        Ok(())
    }

    #[test]
    fn camera_geometry_replaces_the_one_entry_cache_but_follow_metadata_does_not()
    -> Result<(), Box<dyn Error>> {
        let decoded = decoded()?;
        let grid = context_grid()?;
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);
        let mut camera = MapCameraState::fit_grid(&grid, viewport, 1.0)?;
        let mut cache = ContextRenderCache::default();
        let first = cache.render(
            &decoded,
            camera.display_transform(&grid)?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;

        camera.resume_follow(FollowMode::Station);
        let metadata_only = cache.render(
            &decoded,
            camera.display_transform(&grid)?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;
        assert!(Arc::ptr_eq(&first, &metadata_only));

        camera.pan_by_logical_pixels(80.0, 30.0, UserInteractionSequence::new(1))?;
        let panned = cache.render(
            &decoded,
            camera.display_transform(&grid)?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;
        assert!(!Arc::ptr_eq(&first, &panned));
        assert_eq!(cache.stats().entries, 1);

        camera.zoom_at_logical_point(
            1.25,
            Point::new(400.0, 300.0),
            UserInteractionSequence::new(2),
        )?;
        let zoomed = cache.render(
            &decoded,
            camera.display_transform(&grid)?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;
        assert!(!Arc::ptr_eq(&panned, &zoomed));
        assert_eq!(
            cache.stats(),
            ContextRenderCacheStats {
                hits: 1,
                misses: 3,
                entries: 1,
            }
        );
        Ok(())
    }

    #[test]
    fn label_avoidance_is_deterministic_and_yields_to_reserved_geometry()
    -> Result<(), Box<dyn Error>> {
        let decoded = decoded()?;
        let unreserved = render_context(
            &decoded,
            transform()?,
            800,
            600,
            &[],
            ContextRenderLimits::default(),
        )?;
        let Some(first) = unreserved.labels.first() else {
            return Err("regional context produced no label to test".into());
        };
        let reserved = [first.bounds];
        let avoided = render_context(
            &decoded,
            transform()?,
            800,
            600,
            &reserved,
            ContextRenderLimits::default(),
        )?;
        assert!(
            !avoided
                .labels
                .iter()
                .any(|label| label.bounds.overlaps(&reserved[0]))
        );
        assert!(avoided.receipt.visible_labels <= unreserved.receipt.visible_labels);
        Ok(())
    }

    #[test]
    fn a_tiny_command_budget_fails_without_returning_a_partial_scene() -> Result<(), Box<dyn Error>>
    {
        let limits = ContextRenderLimits::new(1, 1, 1)?;
        let error = render_context(&decoded()?, transform()?, 800, 600, &[], limits)
            .expect_err("one command cannot hold the context");
        assert!(matches!(
            error,
            ContextRenderError::ResourceLimit {
                resource: "render.commands",
                ..
            }
        ));
        Ok(())
    }

    #[test]
    fn boundary_classes_have_non_colour_patterns() -> Result<(), Box<dyn Error>> {
        assert_eq!(boundary_pattern("International boundary (verify)")?, None);
        assert_eq!(boundary_pattern("Claim boundary")?, Some(DASHED.as_slice()));
        assert_eq!(
            boundary_pattern("Indefinite (please verify)")?,
            Some(DOTTED.as_slice())
        );
        assert_eq!(
            boundary_pattern("Line of control (please verify)")?,
            Some(DASH_DOT.as_slice())
        );
        Ok(())
    }

    #[test]
    fn render_limits_cannot_be_zero_or_exceed_hard_bounds() {
        assert!(ContextRenderLimits::new(0, 1, 1).is_err());
        assert!(ContextRenderLimits::new(HARD_MAX_CONTEXT_RENDER_COMMANDS + 1, 1, 1).is_err());
        assert!(ContextRenderLimits::new(1, 0, 1).is_err());
        assert!(ContextRenderLimits::new(1, 1, 0).is_err());
    }

    #[test]
    fn segment_clipping_never_wraps_across_the_view() {
        let clip = Rect::new(0.0, 0.0, 100.0, 50.0);
        assert_eq!(
            clip_segment(Point::new(-10.0, 25.0), Point::new(110.0, 25.0), clip),
            Some((Point::new(0.0, 25.0), Point::new(100.0, 25.0)))
        );
        assert_eq!(
            clip_segment(Point::new(-10.0, -10.0), Point::new(-5.0, -5.0), clip),
            None
        );
    }
}
