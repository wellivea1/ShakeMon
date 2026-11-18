//! Pure client-local map camera and geographic-to-display transforms.
//!
//! Scientific products retain their own EPSG:4326 geometry. This module only
//! decides where accepted geometry appears in a viewport; it has no access to
//! the product journal, map packages, files, network, cache, or platform
//! location services. Camera changes therefore cannot revise science.

use std::{error::Error, fmt};

use eew_products::{
    geometry::{GeoPoint, great_circle_km},
    grid::Grid,
};

use crate::{layout::Rect, raster::Point};

/// Highest absolute latitude admitted by the first regional display profile.
///
/// The fitted equirectangular approximation is deliberately regional. A world
/// or polar profile must define its own distortion and wrapping contract rather
/// than letting this one become silently global.
pub const REGIONAL_LATITUDE_LIMIT_DEG: f64 = 85.0;

/// Largest admitted logical-to-physical pixel scale.
///
/// This is a resource/geometry bound, not a list of supported operating-system
/// scale settings. The UI acceptance scales remain 1.0, 1.25, and 1.5.
pub const MAX_DPI_SCALE: f32 = 16.0;

/// Largest pointer-derived pan delta admitted in one interaction.
///
/// Window integrations can occasionally deliver a large synthetic delta after
/// focus or device changes. Clamping one event keeps arithmetic and work
/// bounded while retaining an explicit outcome for the client.
pub const MAX_CAMERA_PAN_DELTA_LOGICAL_PIXELS: f32 = 16_384.0;

/// Furthest the regional camera may zoom in relative to its fitted scale.
pub const MAX_CAMERA_ZOOM_IN_FROM_FIT: f64 = 64.0;

/// Furthest the regional camera may zoom out relative to its fitted scale.
pub const MAX_CAMERA_ZOOM_OUT_FROM_FIT: f64 = 4.0;

/// Smallest zoom factor accepted from one pointer or keyboard event.
pub const MIN_CAMERA_ZOOM_FACTOR_PER_INTERACTION: f64 = 0.25;

/// Largest zoom factor accepted from one pointer or keyboard event.
pub const MAX_CAMERA_ZOOM_FACTOR_PER_INTERACTION: f64 = 4.0;

/// Display projection selected by the client-local camera.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayProjectionProfile {
    /// North-up fitted regional EPSG:4326 display with one ground scale.
    RegionalFitted,
}

/// What geographic subject the camera follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowMode {
    /// Manual camera with no automatic follow target.
    None,
    /// The active event, once an authoritative event product exists.
    ActiveEvent,
    /// A selected station.
    Station,
    /// A selected monitored site.
    Site,
    /// The bounds of all currently displayed scientific products.
    AllProducts,
}

/// Monotonic client-local interaction sequence.
///
/// This is deliberately not UTC, replay time, or a scientific availability
/// clock. It only orders presentation interactions so follow suspension cannot
/// regress when events are delivered out of order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct UserInteractionSequence(u64);

impl UserInteractionSequence {
    /// Builds a client-local interaction sequence.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Returns the ordered integer value.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Result of one bounded presentation-only camera interaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CameraInteractionOutcome {
    /// Whether geographic display geometry changed.
    pub geometry_changed: bool,
    /// Whether an input, zoom, anchor, or target was clamped to a hard bound.
    pub limited: bool,
}

/// Validated regional EPSG:4326 bounds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeographicBounds {
    south_deg: f64,
    north_deg: f64,
    west_deg: f64,
    east_deg: f64,
}

impl GeographicBounds {
    /// Validates one regional north-up extent.
    pub fn new(
        south_deg: f64,
        north_deg: f64,
        west_deg: f64,
        east_deg: f64,
    ) -> Result<Self, CameraError> {
        if !south_deg.is_finite()
            || !north_deg.is_finite()
            || !west_deg.is_finite()
            || !east_deg.is_finite()
        {
            return Err(CameraError::NonFiniteGeographicBounds);
        }
        if north_deg <= south_deg {
            return Err(CameraError::InvalidLatitudeBounds);
        }
        if !(-90.0..=90.0).contains(&south_deg) || !(-90.0..=90.0).contains(&north_deg) {
            return Err(CameraError::LatitudeOutOfRange);
        }
        if west_deg == east_deg {
            return Err(CameraError::InvalidLongitudeBounds);
        }
        if west_deg > east_deg
            || east_deg - west_deg > 180.0
            || (west_deg <= 180.0 && east_deg > 180.0)
            || (west_deg < -180.0 && east_deg >= -180.0)
        {
            return Err(CameraError::AntimeridianUnsupported);
        }
        if !(-180.0..=180.0).contains(&west_deg) || !(-180.0..=180.0).contains(&east_deg) {
            return Err(CameraError::LongitudeOutOfRange);
        }
        if south_deg < -REGIONAL_LATITUDE_LIMIT_DEG || north_deg > REGIONAL_LATITUDE_LIMIT_DEG {
            return Err(CameraError::HighLatitudeUnsupported);
        }
        Ok(Self {
            south_deg,
            north_deg,
            west_deg,
            east_deg,
        })
    }

    /// Validates the geographic contract of a scientific grid.
    pub fn from_grid(grid: &Grid) -> Result<Self, CameraError> {
        if grid.crs != "EPSG:4326" {
            return Err(CameraError::UnsupportedCrs);
        }
        Self::new(
            grid.min_latitude_deg(),
            grid.max_latitude_deg(),
            grid.min_longitude_deg(),
            grid.max_longitude_deg(),
        )
    }

    /// Southern latitude bound.
    #[must_use]
    pub const fn south_deg(self) -> f64 {
        self.south_deg
    }

    /// Northern latitude bound.
    #[must_use]
    pub const fn north_deg(self) -> f64 {
        self.north_deg
    }

    /// Western longitude bound.
    #[must_use]
    pub const fn west_deg(self) -> f64 {
        self.west_deg
    }

    /// Eastern longitude bound.
    #[must_use]
    pub const fn east_deg(self) -> f64 {
        self.east_deg
    }

    /// Geographic centre of the bounds.
    #[must_use]
    pub fn centre(self) -> (f64, f64) {
        (
            f64::midpoint(self.south_deg, self.north_deg),
            f64::midpoint(self.west_deg, self.east_deg),
        )
    }
}

/// Typed refusal from the pure camera/display boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraError {
    /// The product CRS is not the first profile's exact EPSG:4326 contract.
    UnsupportedCrs,
    /// At least one geographic bound is NaN or infinite.
    NonFiniteGeographicBounds,
    /// North is not strictly greater than south.
    InvalidLatitudeBounds,
    /// A latitude lies outside the geographic domain.
    LatitudeOutOfRange,
    /// East and west are identical.
    InvalidLongitudeBounds,
    /// A longitude lies outside the geographic domain.
    LongitudeOutOfRange,
    /// The extent crosses or effectively wraps the antimeridian.
    AntimeridianUnsupported,
    /// The regional profile does not support the requested high latitude.
    HighLatitudeUnsupported,
    /// The viewport is non-finite, empty, or inverted.
    InvalidViewport,
    /// The logical-to-physical pixel scale is non-finite or outside its bound.
    InvalidDpiScale,
    /// The geographic extent cannot produce a finite positive scale.
    InvalidScale,
    /// A client-local interaction arrived at or before the retained sequence.
    InteractionSequenceRegression,
    /// A pointer or keyboard interaction contained NaN or infinity.
    NonFiniteInteraction,
    /// A zoom factor was zero or negative.
    InvalidZoomFactor,
    /// The client-local interaction counter has no successor.
    InteractionSequenceExhausted,
}

impl fmt::Display for CameraError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::UnsupportedCrs => "map unavailable: unsupported CRS",
            Self::NonFiniteGeographicBounds => "map unavailable: geographic bounds are not finite",
            Self::InvalidLatitudeBounds => {
                "map unavailable: latitude bounds are degenerate or inverted"
            }
            Self::LatitudeOutOfRange => "map unavailable: latitude lies outside [-90, 90]",
            Self::InvalidLongitudeBounds => "map unavailable: longitude bounds are degenerate",
            Self::LongitudeOutOfRange => "map unavailable: longitude lies outside [-180, 180]",
            Self::AntimeridianUnsupported => {
                "map unavailable: the regional profile does not cross the antimeridian"
            }
            Self::HighLatitudeUnsupported => {
                "map unavailable: the regional profile does not support this latitude"
            }
            Self::InvalidViewport => "map unavailable: viewport is empty or not finite",
            Self::InvalidDpiScale => "map unavailable: DPI scale is outside the supported bound",
            Self::InvalidScale => "map unavailable: geographic scale is not finite and positive",
            Self::InteractionSequenceRegression => "map interaction sequence regressed or repeated",
            Self::NonFiniteInteraction => "map interaction contains a non-finite value",
            Self::InvalidZoomFactor => "map zoom factor must be finite and positive",
            Self::InteractionSequenceExhausted => "map interaction sequence is exhausted",
        })
    }
}

impl Error for CameraError {}

/// Client-local camera state.
///
/// The current profile is fitted and north-up. Its geographic target, scale,
/// viewport, DPI, follow state, and interaction order are presentation state
/// only and are never serialized into scientific products or the journal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapCameraState {
    center_latitude_deg: f64,
    center_longitude_deg: f64,
    kilometres_per_logical_pixel: f64,
    fitted_kilometres_per_logical_pixel: f64,
    kilometres_per_latitude_degree: f64,
    kilometres_per_longitude_degree: f64,
    viewport: Rect,
    dpi_scale: f32,
    profile: DisplayProjectionProfile,
    follow_mode: FollowMode,
    last_user_interaction: Option<UserInteractionSequence>,
    fitted_bounds: GeographicBounds,
}

impl MapCameraState {
    /// Fits one scientific grid into a viewport at one ground scale.
    pub fn fit_grid(grid: &Grid, viewport: Rect, dpi_scale: f32) -> Result<Self, CameraError> {
        Self::fit_bounds(GeographicBounds::from_grid(grid)?, viewport, dpi_scale)
    }

    /// Fits validated regional bounds into a viewport at one ground scale.
    pub fn fit_bounds(
        bounds: GeographicBounds,
        viewport: Rect,
        dpi_scale: f32,
    ) -> Result<Self, CameraError> {
        validate_viewport(viewport)?;
        validate_dpi_scale(dpi_scale)?;
        let (width_km, height_km) = extent_km(bounds)?;
        let pixels_per_kilometre =
            (f64::from(viewport.width) / width_km).min(f64::from(viewport.height) / height_km);
        if !pixels_per_kilometre.is_finite() || pixels_per_kilometre <= 0.0 {
            return Err(CameraError::InvalidScale);
        }
        let kilometres_per_logical_pixel = pixels_per_kilometre.recip();
        let (center_latitude_deg, center_longitude_deg) = bounds.centre();
        let kilometres_per_latitude_degree = height_km / (bounds.north_deg - bounds.south_deg);
        let kilometres_per_longitude_degree = width_km / (bounds.east_deg - bounds.west_deg);
        Ok(Self {
            center_latitude_deg,
            center_longitude_deg,
            kilometres_per_logical_pixel,
            fitted_kilometres_per_logical_pixel: kilometres_per_logical_pixel,
            kilometres_per_latitude_degree,
            kilometres_per_longitude_degree,
            viewport,
            dpi_scale,
            profile: DisplayProjectionProfile::RegionalFitted,
            follow_mode: FollowMode::AllProducts,
            last_user_interaction: None,
            fitted_bounds: bounds,
        })
    }

    /// Geographic latitude retained at the viewport centre.
    #[must_use]
    pub const fn center_latitude_deg(self) -> f64 {
        self.center_latitude_deg
    }

    /// Geographic longitude retained at the viewport centre.
    #[must_use]
    pub const fn center_longitude_deg(self) -> f64 {
        self.center_longitude_deg
    }

    /// Ground kilometres represented by one logical UI pixel.
    #[must_use]
    pub const fn kilometres_per_logical_pixel(self) -> f64 {
        self.kilometres_per_logical_pixel
    }

    /// Display zoom relative to the fitted target (`1` is exact fit).
    #[must_use]
    pub fn zoom_from_fit(self) -> f64 {
        self.fitted_kilometres_per_logical_pixel / self.kilometres_per_logical_pixel
    }

    /// Ground kilometres represented by one physical display pixel.
    #[must_use]
    pub fn kilometres_per_physical_pixel(self) -> f64 {
        self.kilometres_per_logical_pixel / f64::from(self.dpi_scale)
    }

    /// Logical viewport rectangle.
    #[must_use]
    pub const fn viewport(self) -> Rect {
        self.viewport
    }

    /// Logical-to-physical pixel scale.
    #[must_use]
    pub const fn dpi_scale(self) -> f32 {
        self.dpi_scale
    }

    /// Active display projection profile.
    #[must_use]
    pub const fn profile(self) -> DisplayProjectionProfile {
        self.profile
    }

    /// Active automatic follow mode.
    #[must_use]
    pub const fn follow_mode(self) -> FollowMode {
        self.follow_mode
    }

    /// Latest ordered manual interaction, if any.
    #[must_use]
    pub const fn last_user_interaction(self) -> Option<UserInteractionSequence> {
        self.last_user_interaction
    }

    /// Bounds used by the current fitted fallback.
    #[must_use]
    pub const fn fitted_bounds(self) -> GeographicBounds {
        self.fitted_bounds
    }

    /// Whether the retained camera target is the exact geometry of this grid.
    pub fn fitted_target_matches_grid(self, grid: &Grid) -> Result<bool, CameraError> {
        Ok(self.fitted_bounds == GeographicBounds::from_grid(grid)?)
    }

    /// Whether viewport and DPI already match this frame.
    #[must_use]
    pub fn viewport_matches(self, viewport: Rect, dpi_scale: f32) -> bool {
        self.viewport == viewport && self.dpi_scale == dpi_scale
    }

    /// Whether this state is still the exact fitted camera for the inputs.
    #[must_use]
    pub fn is_fitted_for(self, grid: &Grid, viewport: Rect, dpi_scale: f32) -> bool {
        let Ok(candidate) = Self::fit_grid(grid, viewport, dpi_scale) else {
            return false;
        };
        self.center_latitude_deg == candidate.center_latitude_deg
            && self.center_longitude_deg == candidate.center_longitude_deg
            && self.kilometres_per_logical_pixel == candidate.kilometres_per_logical_pixel
            && self.fitted_kilometres_per_logical_pixel
                == candidate.fitted_kilometres_per_logical_pixel
            && self.kilometres_per_latitude_degree == candidate.kilometres_per_latitude_degree
            && self.kilometres_per_longitude_degree == candidate.kilometres_per_longitude_degree
            && self.viewport == candidate.viewport
            && self.dpi_scale == candidate.dpi_scale
            && self.profile == candidate.profile
            && self.fitted_bounds == candidate.fitted_bounds
    }

    /// Replaces viewport/DPI while preserving target and logical zoom.
    ///
    /// GIS-0 exposes this deterministic geometry operation; the current
    /// fitted UI still explicitly refits on resize to preserve its historical
    /// no-basemap behavior.
    pub fn resized_preserving_target(
        self,
        viewport: Rect,
        dpi_scale: f32,
    ) -> Result<Self, CameraError> {
        validate_viewport(viewport)?;
        validate_dpi_scale(dpi_scale)?;
        Ok(Self {
            viewport,
            dpi_scale,
            ..self
        })
    }

    /// Refits a changed target/viewport while retaining follow and interaction
    /// history.
    ///
    /// This is the automatic-follow path. It does not manufacture a user
    /// interaction sequence and therefore cannot suspend or resume follow.
    pub fn refitted_preserving_follow_state(
        self,
        grid: &Grid,
        viewport: Rect,
        dpi_scale: f32,
    ) -> Result<Self, CameraError> {
        self.refitted_bounds_preserving_follow_state(
            GeographicBounds::from_grid(grid)?,
            viewport,
            dpi_scale,
        )
    }

    /// Refits a presentation extent while retaining follow/interaction state.
    /// A point-only view does not need to manufacture a scientific grid.
    pub fn refitted_bounds_preserving_follow_state(
        self,
        bounds: GeographicBounds,
        viewport: Rect,
        dpi_scale: f32,
    ) -> Result<Self, CameraError> {
        let mut fitted = Self::fit_bounds(bounds, viewport, dpi_scale)?;
        fitted.follow_mode = self.follow_mode;
        fitted.last_user_interaction = self.last_user_interaction;
        Ok(fitted)
    }

    /// Pans by the logical-pixel delta of the map content.
    ///
    /// Positive X/Y correspond to dragging the map right/down. The retained
    /// centre therefore moves west/north. Pan is limited to one fitted target
    /// span beyond each target edge and to the regional latitude/longitude
    /// domain. Any accepted nonzero manual input suspends follow.
    pub fn pan_by_logical_pixels(
        &mut self,
        delta_x: f32,
        delta_y: f32,
        sequence: UserInteractionSequence,
    ) -> Result<CameraInteractionOutcome, CameraError> {
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return Err(CameraError::NonFiniteInteraction);
        }
        if delta_x == 0.0 && delta_y == 0.0 {
            return Ok(CameraInteractionOutcome::default());
        }
        self.validate_user_interaction(sequence)?;

        let bounded_x = delta_x.clamp(
            -MAX_CAMERA_PAN_DELTA_LOGICAL_PIXELS,
            MAX_CAMERA_PAN_DELTA_LOGICAL_PIXELS,
        );
        let bounded_y = delta_y.clamp(
            -MAX_CAMERA_PAN_DELTA_LOGICAL_PIXELS,
            MAX_CAMERA_PAN_DELTA_LOGICAL_PIXELS,
        );
        let mut limited = bounded_x != delta_x || bounded_y != delta_y;
        let mut candidate = *self;
        let latitude = candidate.center_latitude_deg
            + f64::from(bounded_y) * candidate.kilometres_per_logical_pixel
                / candidate.kilometres_per_latitude_degree;
        let longitude = candidate.center_longitude_deg
            - f64::from(bounded_x) * candidate.kilometres_per_logical_pixel
                / candidate.kilometres_per_longitude_degree;
        let (latitude, longitude, center_limited) = candidate.clamped_center(latitude, longitude);
        limited |= center_limited;
        candidate.center_latitude_deg = latitude;
        candidate.center_longitude_deg = longitude;
        candidate.record_user_interaction(sequence)?;
        let geometry_changed = !candidate.same_display_geometry(*self);
        *self = candidate;
        Ok(CameraInteractionOutcome {
            geometry_changed,
            limited,
        })
    }

    /// Zooms around one logical screen anchor.
    ///
    /// Factors above one zoom in. The geographic point under the anchor is
    /// retained unless a regional pan/zoom bound must clamp it. The scale is
    /// bounded to [`MAX_CAMERA_ZOOM_IN_FROM_FIT`] and
    /// [`MAX_CAMERA_ZOOM_OUT_FROM_FIT`].
    pub fn zoom_at_logical_point(
        &mut self,
        factor: f64,
        anchor: Point,
        sequence: UserInteractionSequence,
    ) -> Result<CameraInteractionOutcome, CameraError> {
        if !factor.is_finite() {
            return Err(CameraError::NonFiniteInteraction);
        }
        if factor <= 0.0 {
            return Err(CameraError::InvalidZoomFactor);
        }
        if !anchor.x.is_finite() || !anchor.y.is_finite() {
            return Err(CameraError::NonFiniteInteraction);
        }
        if factor == 1.0 {
            return Ok(CameraInteractionOutcome::default());
        }
        self.validate_user_interaction(sequence)?;

        let bounded_factor = factor.clamp(
            MIN_CAMERA_ZOOM_FACTOR_PER_INTERACTION,
            MAX_CAMERA_ZOOM_FACTOR_PER_INTERACTION,
        );
        let mut limited = bounded_factor != factor;
        let minimum_scale = self.fitted_kilometres_per_logical_pixel / MAX_CAMERA_ZOOM_IN_FROM_FIT;
        let maximum_scale = self.fitted_kilometres_per_logical_pixel * MAX_CAMERA_ZOOM_OUT_FROM_FIT;
        let requested_scale = self.kilometres_per_logical_pixel / bounded_factor;
        let scale = requested_scale.clamp(minimum_scale, maximum_scale);
        limited |= scale != requested_scale;

        let anchor_x = anchor.x.clamp(self.viewport.x, self.viewport.right());
        let anchor_y = anchor.y.clamp(self.viewport.y, self.viewport.bottom());
        limited |= anchor_x != anchor.x || anchor_y != anchor.y;
        let viewport_center_x = self.viewport.x + self.viewport.width / 2.0;
        let viewport_center_y = self.viewport.y + self.viewport.height / 2.0;
        let offset_x = f64::from(anchor_x - viewport_center_x);
        let offset_y = f64::from(anchor_y - viewport_center_y);
        let anchor_longitude = self.center_longitude_deg
            + offset_x * self.kilometres_per_logical_pixel / self.kilometres_per_longitude_degree;
        let anchor_latitude = self.center_latitude_deg
            - offset_y * self.kilometres_per_logical_pixel / self.kilometres_per_latitude_degree;

        let longitude = anchor_longitude - offset_x * scale / self.kilometres_per_longitude_degree;
        let latitude = anchor_latitude + offset_y * scale / self.kilometres_per_latitude_degree;
        let (latitude, longitude, center_limited) = self.clamped_center(latitude, longitude);
        limited |= center_limited;

        let mut candidate = *self;
        candidate.center_latitude_deg = latitude;
        candidate.center_longitude_deg = longitude;
        candidate.kilometres_per_logical_pixel = scale;
        candidate.record_user_interaction(sequence)?;
        let geometry_changed = !candidate.same_display_geometry(*self);
        *self = candidate;
        Ok(CameraInteractionOutcome {
            geometry_changed,
            limited,
        })
    }

    /// Fits all current product geometry and resumes its explicit follow mode.
    pub fn fit_grid_from_user(
        &mut self,
        grid: &Grid,
        viewport: Rect,
        dpi_scale: f32,
        sequence: UserInteractionSequence,
    ) -> Result<CameraInteractionOutcome, CameraError> {
        self.validate_user_interaction(sequence)?;
        self.fit_bounds_from_user(
            GeographicBounds::from_grid(grid)?,
            viewport,
            dpi_scale,
            sequence,
        )
    }

    /// Fits a validated presentation extent and resumes all-products follow.
    pub fn fit_bounds_from_user(
        &mut self,
        bounds: GeographicBounds,
        viewport: Rect,
        dpi_scale: f32,
        sequence: UserInteractionSequence,
    ) -> Result<CameraInteractionOutcome, CameraError> {
        self.validate_user_interaction(sequence)?;
        let mut candidate = Self::fit_bounds(bounds, viewport, dpi_scale)?;
        candidate.last_user_interaction = Some(sequence);
        candidate.follow_mode = FollowMode::AllProducts;
        let geometry_changed = !candidate.same_display_geometry(*self);
        *self = candidate;
        Ok(CameraInteractionOutcome {
            geometry_changed,
            limited: false,
        })
    }

    /// Records manual interaction and suspends automatic follow atomically.
    pub fn record_user_interaction(
        &mut self,
        sequence: UserInteractionSequence,
    ) -> Result<(), CameraError> {
        self.validate_user_interaction(sequence)?;
        self.last_user_interaction = Some(sequence);
        self.follow_mode = FollowMode::None;
        Ok(())
    }

    /// Resumes an explicit follow mode without altering interaction history.
    pub fn resume_follow(&mut self, follow_mode: FollowMode) {
        self.follow_mode = follow_mode;
    }

    /// Creates the renderer-independent transform for one accepted grid.
    pub fn display_transform(self, grid: &Grid) -> Result<DisplayTransform, CameraError> {
        self.display_transform_for_bounds(GeographicBounds::from_grid(grid)?)
    }

    /// Creates a transform for validated presentation bounds without a grid.
    pub fn display_transform_for_bounds(
        self,
        bounds: GeographicBounds,
    ) -> Result<DisplayTransform, CameraError> {
        DisplayTransform::from_camera(bounds, self)
    }

    fn validate_user_interaction(
        self,
        sequence: UserInteractionSequence,
    ) -> Result<(), CameraError> {
        if self
            .last_user_interaction
            .is_some_and(|previous| sequence <= previous)
        {
            Err(CameraError::InteractionSequenceRegression)
        } else {
            Ok(())
        }
    }

    fn clamped_center(self, latitude: f64, longitude: f64) -> (f64, f64, bool) {
        let latitude_span = self.fitted_bounds.north_deg - self.fitted_bounds.south_deg;
        let longitude_span = self.fitted_bounds.east_deg - self.fitted_bounds.west_deg;
        let minimum_latitude =
            (self.fitted_bounds.south_deg - latitude_span).max(-REGIONAL_LATITUDE_LIMIT_DEG);
        let maximum_latitude =
            (self.fitted_bounds.north_deg + latitude_span).min(REGIONAL_LATITUDE_LIMIT_DEG);
        let minimum_longitude = (self.fitted_bounds.west_deg - longitude_span).max(-180.0);
        let maximum_longitude = (self.fitted_bounds.east_deg + longitude_span).min(180.0);
        let clamped_latitude = latitude.clamp(minimum_latitude, maximum_latitude);
        let clamped_longitude = longitude.clamp(minimum_longitude, maximum_longitude);
        (
            clamped_latitude,
            clamped_longitude,
            clamped_latitude != latitude || clamped_longitude != longitude,
        )
    }

    fn same_display_geometry(self, other: Self) -> bool {
        self.center_latitude_deg == other.center_latitude_deg
            && self.center_longitude_deg == other.center_longitude_deg
            && self.kilometres_per_logical_pixel == other.kilometres_per_logical_pixel
            && self.kilometres_per_latitude_degree == other.kilometres_per_latitude_degree
            && self.kilometres_per_longitude_degree == other.kilometres_per_longitude_degree
            && self.viewport == other.viewport
            && self.dpi_scale == other.dpi_scale
            && self.profile == other.profile
    }
}

/// Pure geographic-to-screen transform derived from camera and grid geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayTransform {
    bounds: GeographicBounds,
    content: Rect,
    camera: MapCameraState,
}

impl DisplayTransform {
    /// Fits and transforms one grid in a single convenience operation.
    pub fn fit_grid(grid: &Grid, viewport: Rect, dpi_scale: f32) -> Result<Self, CameraError> {
        MapCameraState::fit_grid(grid, viewport, dpi_scale)?.display_transform(grid)
    }

    fn from_camera(bounds: GeographicBounds, camera: MapCameraState) -> Result<Self, CameraError> {
        let width = narrow(
            (bounds.east_deg - bounds.west_deg) * camera.kilometres_per_longitude_degree
                / camera.kilometres_per_logical_pixel,
        );
        let height = narrow(
            (bounds.north_deg - bounds.south_deg) * camera.kilometres_per_latitude_degree
                / camera.kilometres_per_logical_pixel,
        );
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Err(CameraError::InvalidScale);
        }

        let viewport = camera.viewport;
        let (grid_center_latitude, grid_center_longitude) = bounds.centre();
        let viewport_center_x = viewport.x + viewport.width / 2.0;
        let viewport_center_y = viewport.y + viewport.height / 2.0;
        let grid_center_x = viewport_center_x
            + narrow(
                (grid_center_longitude - camera.center_longitude_deg)
                    * camera.kilometres_per_longitude_degree
                    / camera.kilometres_per_logical_pixel,
            );
        let grid_center_y = viewport_center_y
            - narrow(
                (grid_center_latitude - camera.center_latitude_deg)
                    * camera.kilometres_per_latitude_degree
                    / camera.kilometres_per_logical_pixel,
            );
        let content = Rect::new(
            grid_center_x - width / 2.0,
            grid_center_y - height / 2.0,
            width,
            height,
        );
        Ok(Self {
            bounds,
            content,
            camera,
        })
    }

    /// The region the grid occupies in logical screen pixels.
    #[must_use]
    pub const fn content(self) -> Rect {
        self.content
    }

    /// Geographic extent of the viewport for cartographic context. Scientific
    /// selection continues to use its own original transform and cell bounds.
    #[must_use]
    pub fn context_extent(self) -> Self {
        let rect = self.viewport();
        let (north, west) = self.unproject(Point::new(rect.x, rect.y));
        let (south, east) = self.unproject(Point::new(rect.right(), rect.bottom()));
        GeographicBounds::new(
            south.max(-REGIONAL_LATITUDE_LIMIT_DEG),
            north.min(REGIONAL_LATITUDE_LIMIT_DEG),
            west.max(-180.0),
            east.min(180.0),
        )
        .and_then(|bounds| self.camera.display_transform_for_bounds(bounds))
        .unwrap_or(self)
    }

    /// The complete logical viewport offered by the client.
    #[must_use]
    pub const fn viewport(self) -> Rect {
        self.camera.viewport
    }

    /// Geographic bounds used by the projection equations.
    #[must_use]
    pub const fn geographic_bounds(self) -> GeographicBounds {
        self.bounds
    }

    /// Camera state from which this transform was derived.
    #[must_use]
    pub const fn camera(self) -> MapCameraState {
        self.camera
    }

    /// Ground kilometres represented by one logical UI pixel.
    #[must_use]
    pub const fn kilometres_per_logical_pixel(self) -> f64 {
        self.camera.kilometres_per_logical_pixel
    }

    /// Projects a latitude/longitude into logical screen coordinates.
    #[must_use]
    pub fn project(self, latitude_deg: f64, longitude_deg: f64) -> Point {
        let longitude_span = self.bounds.east_deg - self.bounds.west_deg;
        let latitude_span = self.bounds.north_deg - self.bounds.south_deg;
        let horizontal = (longitude_deg - self.bounds.west_deg) / longitude_span;
        let vertical = (self.bounds.north_deg - latitude_deg) / latitude_span;
        Point::new(
            self.content.x + narrow(horizontal) * self.content.width,
            self.content.y + narrow(vertical) * self.content.height,
        )
    }

    /// Projects a validated geographic point.
    #[must_use]
    pub fn project_point(self, point: &GeoPoint) -> Point {
        self.project(point.latitude_deg(), point.longitude_deg())
    }

    /// Inverts a logical screen point without clamping it into the grid.
    #[must_use]
    pub fn unproject(self, point: Point) -> (f64, f64) {
        let horizontal = f64::from((point.x - self.content.x) / self.content.width);
        let vertical = f64::from((point.y - self.content.y) / self.content.height);
        let longitude =
            self.bounds.west_deg + horizontal * (self.bounds.east_deg - self.bounds.west_deg);
        let latitude =
            self.bounds.north_deg - vertical * (self.bounds.north_deg - self.bounds.south_deg);
        (latitude, longitude)
    }

    /// Grid cell under a logical screen point, or `None` outside the grid.
    #[must_use]
    pub fn cell_at(self, grid: &Grid, point: Point) -> Option<(u32, u32)> {
        let (latitude, longitude) = self.unproject(point);
        grid.cell_containing(latitude, longitude)
    }

    /// Region occupied by a product's own grid using this camera.
    ///
    /// Overlays may have different bounds from the grid that established the
    /// camera. Their cells must keep their original geographic footprint.
    #[must_use]
    pub fn grid_content(self, grid: &Grid) -> Rect {
        let bounds = GeographicBounds {
            south_deg: grid.min_latitude_deg(),
            north_deg: grid.max_latitude_deg(),
            west_deg: grid.min_longitude_deg(),
            east_deg: grid.max_longitude_deg(),
        };
        if bounds == self.bounds {
            return self.content;
        }
        let northwest = self.project(bounds.north_deg, bounds.west_deg);
        let southeast = self.project(bounds.south_deg, bounds.east_deg);
        Rect::new(
            northwest.x,
            northwest.y,
            southeast.x - northwest.x,
            southeast.y - northwest.y,
        )
    }

    /// Size of one cell on the supplied grid in logical screen pixels.
    #[must_use]
    pub fn cell_size(self, grid: &Grid) -> (f32, f32) {
        let content = self.grid_content(grid);
        (
            content.width / narrow_u32(grid.columns()),
            content.height / narrow_u32(grid.rows()),
        )
    }
}

fn validate_viewport(viewport: Rect) -> Result<(), CameraError> {
    if !viewport.x.is_finite()
        || !viewport.y.is_finite()
        || !viewport.width.is_finite()
        || !viewport.height.is_finite()
        || !viewport.is_positive()
    {
        return Err(CameraError::InvalidViewport);
    }
    Ok(())
}

fn validate_dpi_scale(dpi_scale: f32) -> Result<(), CameraError> {
    if !dpi_scale.is_finite() || dpi_scale <= 0.0 || dpi_scale > MAX_DPI_SCALE {
        return Err(CameraError::InvalidDpiScale);
    }
    Ok(())
}

/// Geographic extent in kilometres at the bounds' centre parallel/meridian.
pub(crate) fn extent_km(bounds: GeographicBounds) -> Result<(f64, f64), CameraError> {
    let (centre_latitude, centre_longitude) = bounds.centre();
    let west = GeoPoint::new(centre_latitude, bounds.west_deg, 0.0)
        .map_err(|_| CameraError::InvalidScale)?;
    let east = GeoPoint::new(centre_latitude, bounds.east_deg, 0.0)
        .map_err(|_| CameraError::InvalidScale)?;
    let south = GeoPoint::new(bounds.south_deg, centre_longitude, 0.0)
        .map_err(|_| CameraError::InvalidScale)?;
    let north = GeoPoint::new(bounds.north_deg, centre_longitude, 0.0)
        .map_err(|_| CameraError::InvalidScale)?;
    let width_km = great_circle_km(&west, &east);
    let height_km = great_circle_km(&south, &north);
    if !width_km.is_finite() || !height_km.is_finite() || width_km <= 0.0 || height_km <= 0.0 {
        return Err(CameraError::InvalidScale);
    }
    Ok((width_km, height_km))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is a bounded fraction of a viewport, far inside f32 range"
)]
fn narrow(value: f64) -> f32 {
    value as f32
}

#[expect(
    clippy::cast_precision_loss,
    reason = "grid dimensions are bounded far below the exact f32 integer limit"
)]
fn narrow_u32(value: u32) -> f32 {
    value as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Grid {
        Grid::new("camera", 34.3, 37.3, -119.1, -116.1, 30, 30).expect("valid grid")
    }

    fn viewport() -> Rect {
        Rect::new(20.0, 40.0, 1200.0, 600.0)
    }

    fn transform() -> DisplayTransform {
        DisplayTransform::fit_grid(&grid(), viewport(), 1.0).expect("supported camera")
    }

    #[test]
    fn geographic_context_covers_the_viewport_without_extending_scientific_cells() {
        let grid = Grid::new("narrow", 34.0, 35.0, -118.1, -118.0, 2, 2).expect("valid extent");
        let view = Rect::new(72.0, 100.0, 1000.0, 600.0);
        let scientific = DisplayTransform::fit_grid(&grid, view, 1.0).expect("camera");
        let map = scientific.context_extent();
        assert!((map.content().x - view.x).abs() < 0.01);
        assert!((map.content().right() - view.right()).abs() < 0.01);
        let centre = grid.cell_center(1, 0).expect("native cell");
        let a = scientific.project_point(&centre);
        let b = map.project_point(&centre);
        assert!((a.x - b.x).abs() < 0.01 && (a.y - b.y).abs() < 0.01);
        assert_eq!(
            scientific.cell_at(&grid, Point::new(view.x + 5.0, view.y + 5.0)),
            None
        );
    }

    #[test]
    fn forward_and_inverse_round_trip_at_bounds_and_interior() {
        let transform = transform();
        for (latitude, longitude) in [
            (34.3, -119.1),
            (37.3, -116.1),
            (35.77, -117.60),
            (36.1, -118.4),
        ] {
            let (round_latitude, round_longitude) =
                transform.unproject(transform.project(latitude, longitude));
            assert!((round_latitude - latitude).abs() < 1.0e-6);
            assert!((round_longitude - longitude).abs() < 1.0e-6);
        }
    }

    #[test]
    fn fitted_content_is_centered_and_uses_one_scale() {
        let grid = grid();
        let transform = transform();
        let content = transform.content();
        let viewport = transform.viewport();
        assert!((content.x - viewport.x - (viewport.right() - content.right())).abs() < 1.0e-4);
        assert!((content.y - viewport.y - (viewport.bottom() - content.bottom())).abs() < 1.0e-4);
        let bounds = GeographicBounds::from_grid(&grid).expect("supported bounds");
        let (width_km, height_km) = extent_km(bounds).expect("measurable bounds");
        let horizontal = width_km / f64::from(content.width);
        let vertical = height_km / f64::from(content.height);
        assert!((horizontal / vertical - 1.0).abs() < 0.01);
    }

    #[test]
    fn resize_and_dpi_preserve_the_geographic_target() {
        let grid = grid();
        let camera = MapCameraState::fit_grid(&grid, viewport(), 1.0).expect("camera");
        let resized = camera
            .resized_preserving_target(Rect::new(5.0, 7.0, 800.0, 900.0), 1.5)
            .expect("resized camera");
        let transform = resized.display_transform(&grid).expect("transform");
        let target = transform.project(
            resized.center_latitude_deg(),
            resized.center_longitude_deg(),
        );
        assert!((target.x - 405.0).abs() < 1.0e-4);
        assert!((target.y - 457.0).abs() < 1.0e-4);
        assert_eq!(
            resized.kilometres_per_logical_pixel(),
            camera.kilometres_per_logical_pixel()
        );
        assert!(
            (resized.kilometres_per_physical_pixel() - camera.kilometres_per_logical_pixel() / 1.5)
                .abs()
                < 1.0e-12
        );
    }

    #[test]
    fn fitted_dpi_changes_physical_density_not_logical_geometry() {
        let grid = grid();
        let one = DisplayTransform::fit_grid(&grid, viewport(), 1.0).expect("one");
        let two = DisplayTransform::fit_grid(&grid, viewport(), 2.0).expect("two");
        assert_eq!(one.content(), two.content());
        assert_eq!(one.project(35.5, -117.5), two.project(35.5, -117.5));
        assert_eq!(
            one.kilometres_per_logical_pixel(),
            two.kilometres_per_logical_pixel()
        );
        assert!(
            (two.camera().kilometres_per_physical_pixel()
                - one.kilometres_per_logical_pixel() / 2.0)
                .abs()
                < 1.0e-12
        );
    }

    #[test]
    fn cell_alignment_uses_the_same_forward_and_inverse_transform() {
        let grid = grid();
        let transform = transform();
        for (row, column) in [(0, 0), (12, 18), (29, 29)] {
            let centre = grid.cell_center(row, column).expect("cell centre");
            assert_eq!(
                transform.cell_at(&grid, transform.project_point(&centre)),
                Some((row, column))
            );
        }
        assert_eq!(
            transform.cell_at(&grid, Point::new(viewport().x - 1.0, viewport().y - 1.0)),
            None
        );
    }

    #[test]
    fn overlapping_grids_share_one_camera_coordinate_system() {
        let reference = grid();
        let nested = Grid::new("nested", 35.0, 36.8, -118.7, -116.8, 18, 19).expect("nested grid");
        let camera = MapCameraState::fit_grid(&reference, viewport(), 1.0).expect("camera");
        let reference_transform = camera
            .display_transform(&reference)
            .expect("reference transform");
        let nested_transform = camera.display_transform(&nested).expect("nested transform");
        for (latitude, longitude) in [(35.2, -118.4), (35.9, -117.5), (36.5, -117.0)] {
            let reference_point = reference_transform.project(latitude, longitude);
            let nested_point = nested_transform.project(latitude, longitude);
            assert!((reference_point.x - nested_point.x).abs() < 1.0e-4);
            assert!((reference_point.y - nested_point.y).abs() < 1.0e-4);
        }
    }

    #[test]
    fn antimeridian_and_high_latitude_are_typed_unsupported_states() {
        assert_eq!(
            GeographicBounds::new(-10.0, 10.0, 170.0, -170.0),
            Err(CameraError::AntimeridianUnsupported)
        );
        let crossing = Grid::new("crossing", -10.0, 10.0, 170.0, 190.0, 2, 2)
            .expect("the product grid does not own wrapping");
        assert_eq!(
            MapCameraState::fit_grid(&crossing, viewport(), 1.0),
            Err(CameraError::AntimeridianUnsupported)
        );
        let polar = Grid::new("polar", 86.0, 87.0, 10.0, 11.0, 2, 2).expect("grid");
        assert_eq!(
            MapCameraState::fit_grid(&polar, viewport(), 1.0),
            Err(CameraError::HighLatitudeUnsupported)
        );
    }

    #[test]
    fn unsupported_crs_viewport_and_dpi_fail_closed() {
        let mut unsupported = grid();
        unsupported.crs = "EPSG:3857".to_owned();
        assert_eq!(
            MapCameraState::fit_grid(&unsupported, viewport(), 1.0),
            Err(CameraError::UnsupportedCrs)
        );
        assert_eq!(
            MapCameraState::fit_grid(&grid(), Rect::new(0.0, 0.0, 0.0, 10.0), 1.0),
            Err(CameraError::InvalidViewport)
        );
        assert_eq!(
            MapCameraState::fit_grid(&grid(), viewport(), f32::NAN),
            Err(CameraError::InvalidDpiScale)
        );
        assert_eq!(
            MapCameraState::fit_grid(&grid(), viewport(), MAX_DPI_SCALE + 1.0),
            Err(CameraError::InvalidDpiScale)
        );
    }

    #[test]
    fn manual_interaction_suspends_follow_without_clock_conflation() {
        let mut camera = MapCameraState::fit_grid(&grid(), viewport(), 1.0).expect("camera");
        assert_eq!(camera.follow_mode(), FollowMode::AllProducts);
        camera
            .record_user_interaction(UserInteractionSequence::new(4))
            .expect("first interaction");
        assert_eq!(camera.follow_mode(), FollowMode::None);
        assert_eq!(
            camera.last_user_interaction(),
            Some(UserInteractionSequence::new(4))
        );
        let before = camera;
        assert_eq!(
            camera.record_user_interaction(UserInteractionSequence::new(4)),
            Err(CameraError::InteractionSequenceRegression)
        );
        assert_eq!(camera, before, "a refused interaction is atomic");
        camera.resume_follow(FollowMode::Station);
        assert_eq!(camera.follow_mode(), FollowMode::Station);
        assert_eq!(
            camera.last_user_interaction(),
            Some(UserInteractionSequence::new(4))
        );
    }

    #[test]
    fn zoom_retains_its_anchor_and_pan_changes_only_display_state() {
        let grid = grid();
        let original_grid = grid.clone();
        let mut camera = MapCameraState::fit_grid(&grid, viewport(), 1.0).expect("camera");
        let anchor = Point::new(475.0, 260.0);
        let before = camera.display_transform(&grid).expect("before");
        let geographic_anchor = before.unproject(anchor);
        let fitted_scale = camera.kilometres_per_logical_pixel();

        let zoom = camera
            .zoom_at_logical_point(2.0, anchor, UserInteractionSequence::new(1))
            .expect("bounded zoom");
        assert_eq!(
            zoom,
            CameraInteractionOutcome {
                geometry_changed: true,
                limited: false,
            }
        );
        assert_eq!(camera.follow_mode(), FollowMode::None);
        assert!((camera.zoom_from_fit() - 2.0).abs() < 1.0e-12);
        assert!((camera.kilometres_per_logical_pixel() - fitted_scale / 2.0).abs() < 1.0e-12);
        let after_zoom = camera.display_transform(&grid).expect("after zoom");
        let reprojected = after_zoom.project(geographic_anchor.0, geographic_anchor.1);
        assert!((reprojected.x - anchor.x).abs() < 1.0e-3);
        assert!((reprojected.y - anchor.y).abs() < 1.0e-3);

        let center_before_pan = (camera.center_latitude_deg(), camera.center_longitude_deg());
        let pan = camera
            .pan_by_logical_pixels(80.0, -40.0, UserInteractionSequence::new(2))
            .expect("bounded pan");
        assert!(pan.geometry_changed);
        assert!(!pan.limited);
        assert!(camera.center_latitude_deg() < center_before_pan.0);
        assert!(camera.center_longitude_deg() < center_before_pan.1);
        assert_eq!(
            grid, original_grid,
            "camera interaction cannot revise science"
        );
    }

    #[test]
    fn pan_zoom_limits_are_explicit_and_state_remains_finite() {
        let grid = grid();
        let mut camera = MapCameraState::fit_grid(&grid, viewport(), 1.0).expect("camera");
        let pan = camera
            .pan_by_logical_pixels(f32::MAX, -f32::MAX, UserInteractionSequence::new(1))
            .expect("large finite pan is clamped");
        assert!(pan.limited);
        assert!(camera.center_latitude_deg().is_finite());
        assert!(camera.center_longitude_deg().is_finite());
        assert!(camera.center_latitude_deg() >= -REGIONAL_LATITUDE_LIMIT_DEG);
        assert!(camera.center_latitude_deg() <= REGIONAL_LATITUDE_LIMIT_DEG);
        assert!((-180.0..=180.0).contains(&camera.center_longitude_deg()));

        let zoom = camera
            .zoom_at_logical_point(
                f64::MAX,
                Point::new(-f32::MAX, f32::MAX),
                UserInteractionSequence::new(2),
            )
            .expect("large finite zoom is clamped");
        assert!(zoom.limited);
        assert!(camera.kilometres_per_logical_pixel().is_finite());
        assert!(camera.zoom_from_fit() <= MAX_CAMERA_ZOOM_IN_FROM_FIT);
        assert!(camera.zoom_from_fit() >= MAX_CAMERA_ZOOM_OUT_FROM_FIT.recip());
    }

    #[test]
    fn malformed_interactions_fail_atomically() {
        let mut camera = MapCameraState::fit_grid(&grid(), viewport(), 1.0).expect("camera");
        for result in [
            camera.pan_by_logical_pixels(f32::NAN, 0.0, UserInteractionSequence::new(1)),
            camera.zoom_at_logical_point(
                f64::NAN,
                Point::new(1.0, 1.0),
                UserInteractionSequence::new(1),
            ),
            camera.zoom_at_logical_point(
                0.0,
                Point::new(1.0, 1.0),
                UserInteractionSequence::new(1),
            ),
        ] {
            assert!(result.is_err());
            assert_eq!(camera.last_user_interaction(), None);
            assert_eq!(camera.follow_mode(), FollowMode::AllProducts);
        }
    }

    #[test]
    fn fit_resumes_all_product_follow_and_preserves_ordering() {
        let grid = grid();
        let mut camera = MapCameraState::fit_grid(&grid, viewport(), 1.0).expect("camera");
        camera
            .pan_by_logical_pixels(100.0, 50.0, UserInteractionSequence::new(4))
            .expect("pan");
        assert_eq!(camera.follow_mode(), FollowMode::None);
        assert!(!camera.is_fitted_for(&grid, viewport(), 1.0));

        let outcome = camera
            .fit_grid_from_user(&grid, viewport(), 1.0, UserInteractionSequence::new(5))
            .expect("fit");
        assert!(outcome.geometry_changed);
        assert_eq!(camera.follow_mode(), FollowMode::AllProducts);
        assert_eq!(
            camera.last_user_interaction(),
            Some(UserInteractionSequence::new(5))
        );
        assert!(camera.is_fitted_for(&grid, viewport(), 1.0));

        let before = camera;
        assert_eq!(
            camera.fit_grid_from_user(&grid, viewport(), 1.0, UserInteractionSequence::new(5),),
            Err(CameraError::InteractionSequenceRegression)
        );
        assert_eq!(camera, before);
    }

    #[test]
    fn automatic_refit_preserves_follow_and_interaction_history() {
        let grid = grid();
        let mut camera = MapCameraState::fit_grid(&grid, viewport(), 1.0).expect("camera");
        camera
            .record_user_interaction(UserInteractionSequence::new(8))
            .expect("interaction");
        camera.resume_follow(FollowMode::AllProducts);
        let refitted = camera
            .refitted_preserving_follow_state(&grid, Rect::new(0.0, 0.0, 800.0, 900.0), 1.5)
            .expect("refit");
        assert_eq!(refitted.follow_mode(), FollowMode::AllProducts);
        assert_eq!(
            refitted.last_user_interaction(),
            Some(UserInteractionSequence::new(8))
        );
        assert!(refitted.is_fitted_for(&grid, Rect::new(0.0, 0.0, 800.0, 900.0), 1.5));
    }

    #[test]
    fn fit_identity_is_deterministic_and_does_not_change_the_grid() {
        let grid = grid();
        let original = grid.clone();
        let first = MapCameraState::fit_grid(&grid, viewport(), 1.25).expect("first");
        let second = MapCameraState::fit_grid(&grid, viewport(), 1.25).expect("second");
        assert_eq!(first, second);
        assert!(first.is_fitted_for(&grid, viewport(), 1.25));
        assert!(!first.is_fitted_for(&grid, viewport(), 1.5));
        assert_eq!(grid, original, "camera fitting cannot revise science");
    }
}
