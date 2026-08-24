//! GeoPackage 1.4 vector-feature candidate stack.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::Path;
use std::time::{Duration, Instant};

use geopackage::core::types::{ColumnType, GeometryType};
use geopackage::{
    BoundingBox, ColumnSpec, GeoPackage, GeometrySpec, NewFeature, OpenOptions, TableSchemaBuilder,
    Value, ValueRef,
};
use rusqlite::config::DbConfig;
use rusqlite::limits::Limit;
use rusqlite::{Connection, OpenFlags};

use crate::model::{LogicalFeature, Query, QueryReceipt};
use crate::preflight::{PreflightError, sha256};
use crate::{MAX_FEATURES_PER_ITEM, MAX_ITEM_BYTES, MAX_PACKAGE_BYTES, MAX_POINTS_PER_ITEM};

const TABLE_NAME: &str = "context";
const FIXED_LAST_CHANGE: &str = "2026-08-24T00:00:00.000Z";
const MAX_WKB_DEPTH: usize = 16;
const MAX_WKB_PARTS: usize = 100_000;

/// Security settings proven immediately before the crate receives a connection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SqliteHardeningReceipt {
    /// Exact SQLite runtime version.
    pub sqlite_version: String,
    /// Exact package SHA-256.
    pub package_sha256: String,
    /// Schema objects admitted by the whitelist.
    pub schema_objects: usize,
    /// Geometry BLOBs structurally preflighted before the upstream parser.
    pub geometry_blobs: u64,
    /// Quick-check result.
    pub quick_check: String,
    /// Full single-error integrity-check result.
    pub integrity_check: String,
    /// Whether query-only mode was observed.
    pub query_only: bool,
    /// Whether trusted schema was observed disabled.
    pub trusted_schema: bool,
    /// Whether mmap was observed disabled.
    pub mmap_size: i64,
}

/// Read-only, hardened GeoPackage handle.
pub struct GeopackageArchive {
    package: GeoPackage,
    receipt: SqliteHardeningReceipt,
}

/// Non-overlapping bounded-query stages plus a separately repeated raw lookup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GeopackageQueryProfile {
    /// Canonical value-free result.
    pub receipt: QueryReceipt,
    /// `Layer::features_in`: R-tree lookup, GPB/WKB decode, and exact envelope cull.
    pub upstream_lookup_and_geometry_decode_microseconds: u64,
    /// Conversion from upstream owned features into bounded logical features.
    pub logical_decode_microseconds: u64,
    /// Limit/identity checks and canonical receipt construction.
    pub canonicalization_microseconds: u64,
    /// Complete bounded viewport path; excludes the repeated lookup-only probe.
    pub total_viewport_microseconds: u64,
    /// Repeated raw R-tree/zoom lookup after the bounded total stopped.
    pub lookup_only_microseconds: Option<u64>,
    /// Rows returned by the upstream exact-envelope path before zoom filtering.
    pub upstream_features: u64,
    /// R-tree/zoom candidates in the repeated lookup-only probe.
    pub lookup_candidates: Option<u64>,
    /// Candidate geometry BLOB bytes declared by SQLite.
    pub candidate_geometry_blob_bytes: Option<u64>,
    /// Conservative R-tree candidates removed by the exact geometry-envelope check.
    pub cull_rejected_features: Option<u64>,
    /// Returned features by logical layer.
    pub layer_counts: BTreeMap<String, u64>,
}

/// Cancellation seams between every bounded candidate-open stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenCheckpoint {
    /// Before the package is read.
    BeforeFileRead,
    /// After the bounded package read.
    AfterFileRead,
    /// After the raw SQLite/GeoPackage header preflight.
    AfterHeaderPreflight,
    /// After the read-only SQLite handle is created.
    AfterConnectionOpen,
    /// After connection hardening is applied.
    AfterHardening,
    /// After the exact schema whitelist.
    AfterSchema,
    /// After catalogue validation.
    AfterCatalog,
    /// After SQLite quick/integrity/foreign-key checks.
    AfterIntegrity,
    /// After every geometry BLOB is bounded and structurally preflighted.
    AfterGeometryPreflight,
    /// After the upstream GeoPackage wrapper accepts the hardened connection.
    AfterUpstreamOpen,
    /// After the complete R-tree audit and before the archive is returned.
    AfterRtreeAudit,
}

/// Typed cancellation returned before an archive can become visible.
#[derive(Debug, thiserror::Error)]
#[error("GeoPackage open cancelled at {}", checkpoint.as_str())]
pub struct OpenCancelled {
    checkpoint: OpenCheckpoint,
}

impl OpenCancelled {
    /// Exact checkpoint that observed cancellation.
    #[must_use]
    pub const fn checkpoint(&self) -> OpenCheckpoint {
        self.checkpoint
    }
}

impl OpenCheckpoint {
    /// Frozen ordered cancellation corpus.
    pub const ALL: [Self; 11] = [
        Self::BeforeFileRead,
        Self::AfterFileRead,
        Self::AfterHeaderPreflight,
        Self::AfterConnectionOpen,
        Self::AfterHardening,
        Self::AfterSchema,
        Self::AfterCatalog,
        Self::AfterIntegrity,
        Self::AfterGeometryPreflight,
        Self::AfterUpstreamOpen,
        Self::AfterRtreeAudit,
    ];

    /// Stable machine name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BeforeFileRead => "before_file_read",
            Self::AfterFileRead => "after_file_read",
            Self::AfterHeaderPreflight => "after_header_preflight",
            Self::AfterConnectionOpen => "after_connection_open",
            Self::AfterHardening => "after_hardening",
            Self::AfterSchema => "after_schema",
            Self::AfterCatalog => "after_catalog",
            Self::AfterIntegrity => "after_integrity",
            Self::AfterGeometryPreflight => "after_geometry_preflight",
            Self::AfterUpstreamOpen => "after_upstream_open",
            Self::AfterRtreeAudit => "after_rtree_audit",
        }
    }

    /// Parses a frozen machine name.
    pub fn parse(value: &str) -> anyhow::Result<Self> {
        Self::ALL
            .into_iter()
            .find(|checkpoint| checkpoint.as_str() == value)
            .ok_or_else(|| anyhow::anyhow!("unknown GeoPackage open checkpoint {value}"))
    }
}

impl GeopackageArchive {
    /// Opens an immutable candidate under the registered SQLite profile.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Self::open_inner(path, None)
    }

    /// Opens while deterministically injecting cancellation at one checkpoint.
    pub fn open_cancel_at(path: &Path, checkpoint: OpenCheckpoint) -> anyhow::Result<Self> {
        Self::open_inner(path, Some(checkpoint))
    }

    fn open_inner(path: &Path, cancel_at: Option<OpenCheckpoint>) -> anyhow::Result<Self> {
        check_cancel(cancel_at, OpenCheckpoint::BeforeFileRead)?;
        let bytes = std::fs::read(path)?;
        check_cancel(cancel_at, OpenCheckpoint::AfterFileRead)?;
        preflight_sqlite_header(&bytes)?;
        check_cancel(cancel_at, OpenCheckpoint::AfterHeaderPreflight)?;
        let hash = sha256(&bytes);
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let connection = Connection::open_with_flags(path, flags)?;
        check_cancel(cancel_at, OpenCheckpoint::AfterConnectionOpen)?;
        connection.busy_timeout(Duration::from_millis(100))?;
        apply_hardening(&connection)?;
        check_cancel(cancel_at, OpenCheckpoint::AfterHardening)?;
        let schema_objects = whitelist_schema(&connection)?;
        check_cancel(cancel_at, OpenCheckpoint::AfterSchema)?;
        validate_catalog(&connection)?;
        check_cancel(cancel_at, OpenCheckpoint::AfterCatalog)?;
        let quick_check: String =
            connection.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        if quick_check != "ok" {
            anyhow::bail!("GeoPackage quick_check failed: {quick_check}")
        }
        let integrity_check: String =
            connection.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
        if integrity_check != "ok" {
            anyhow::bail!("GeoPackage integrity_check failed: {integrity_check}")
        }
        let foreign_key_failures: i64 =
            connection.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })?;
        if foreign_key_failures != 0 {
            anyhow::bail!("GeoPackage foreign-key check found {foreign_key_failures} failures")
        }
        check_cancel(cancel_at, OpenCheckpoint::AfterIntegrity)?;
        let geometry_blobs = preflight_all_geometry_blobs(&connection)?;
        check_cancel(cancel_at, OpenCheckpoint::AfterGeometryPreflight)?;
        let query_only = pragma_bool(&connection, "query_only")?;
        let trusted_schema = pragma_bool(&connection, "trusted_schema")?;
        let mmap_size: i64 = connection.query_row("PRAGMA mmap_size", [], |row| row.get(0))?;
        if !query_only || trusted_schema || mmap_size != 0 {
            anyhow::bail!("SQLite hardening pragmas did not remain in force")
        }
        let sqlite_version: String =
            connection.query_row("SELECT sqlite_version()", [], |row| row.get(0))?;
        let package = OpenOptions::new().from_connection(connection)?;
        check_cancel(cancel_at, OpenCheckpoint::AfterUpstreamOpen)?;
        let layer = package.layer(TABLE_NAME)?;
        if !matches!(
            layer.spatial_index_status()?,
            geopackage::SpatialIndexStatus::Current
        ) {
            anyhow::bail!("GeoPackage context layer does not have the exact current R-tree profile")
        }
        let audit = layer.audit_spatial_index()?;
        if !audit.is_consistent() || audit.indexable != usize::try_from(geometry_blobs)? {
            anyhow::bail!("GeoPackage R-tree contents do not exactly cover the admitted geometries")
        }
        check_cancel(cancel_at, OpenCheckpoint::AfterRtreeAudit)?;
        Ok(Self {
            package,
            receipt: SqliteHardeningReceipt {
                sqlite_version,
                package_sha256: hash,
                schema_objects,
                geometry_blobs,
                quick_check,
                integrity_check,
                query_only,
                trusted_schema,
                mmap_size,
            },
        })
    }

    /// Connection-hardening receipt.
    #[must_use]
    pub const fn receipt(&self) -> &SqliteHardeningReceipt {
        &self.receipt
    }

    /// Reads and preflights the complete logical feature sequence.
    pub fn all_features(&self) -> anyhow::Result<Vec<LogicalFeature>> {
        let layer = self.package.layer(TABLE_NAME)?;
        let mut features = Vec::new();
        for feature in layer.features()? {
            features.push(decode_feature(feature?)?);
            if features.len() > MAX_FEATURES_PER_ITEM {
                anyhow::bail!("GeoPackage feature count exceeds registered ceiling")
            }
        }
        enforce_decoded_limits(&features)?;
        enforce_unique_ids(&features)?;
        Ok(features)
    }

    /// Executes one R-tree viewport lookup and canonicalizes its result.
    pub fn query(&self, query: Query) -> anyhow::Result<QueryReceipt> {
        Ok(self.query_profiled(query, false)?.receipt)
    }

    /// Profiles one bounded viewport query without changing its semantics.
    ///
    /// The upstream API eagerly materializes rows, so its index lookup and
    /// GPB/WKB decode cannot be split without replacing the candidate API. A
    /// lookup-only SQL probe therefore runs only after the registered total has
    /// stopped and is reported as a repeated, non-additive measurement.
    pub fn query_profiled(
        &self,
        query: Query,
        include_lookup_only: bool,
    ) -> anyhow::Result<GeopackageQueryProfile> {
        let total_start = Instant::now();
        let layer = self.package.layer(TABLE_NAME)?;
        let bbox = BoundingBox::new(query.west, query.south, query.east, query.north);
        let upstream_start = Instant::now();
        let upstream: Vec<_> = layer.features_in(bbox)?.collect::<Result<_, _>>()?;
        let upstream_lookup_and_geometry_decode_microseconds =
            elapsed_microseconds(upstream_start.elapsed());
        let upstream_features = u64::try_from(upstream.len())?;

        let logical_start = Instant::now();
        let mut selected = Vec::new();
        for feature in upstream {
            let feature = decode_feature(feature)?;
            if feature.zoom.is_none_or(|zoom| zoom == query.zoom) {
                selected.push(feature);
            }
            if selected.len() > MAX_FEATURES_PER_ITEM {
                anyhow::bail!("GeoPackage query feature count exceeds registered ceiling")
            }
        }
        let logical_decode_microseconds = elapsed_microseconds(logical_start.elapsed());

        let canonical_start = Instant::now();
        enforce_decoded_limits(&selected)?;
        enforce_unique_ids(&selected)?;
        let mut layer_counts = BTreeMap::new();
        for feature in &selected {
            let count = layer_counts.entry(feature.layer.clone()).or_insert(0_u64);
            *count = count
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("GeoPackage layer count overflow"))?;
        }
        let receipt = QueryReceipt::from_features(query, &selected)?;
        let canonicalization_microseconds = elapsed_microseconds(canonical_start.elapsed());
        let total_viewport_microseconds = elapsed_microseconds(total_start.elapsed());

        let (lookup_only_microseconds, lookup_candidates, candidate_geometry_blob_bytes) =
            if include_lookup_only {
                let lookup_start = Instant::now();
                let (candidates, blob_bytes) = self.lookup_only(query)?;
                (
                    Some(elapsed_microseconds(lookup_start.elapsed())),
                    Some(candidates),
                    Some(blob_bytes),
                )
            } else {
                (None, None, None)
            };
        let cull_rejected_features = lookup_candidates.map(|candidates| {
            candidates.saturating_sub(u64::try_from(selected.len()).unwrap_or(u64::MAX))
        });
        if lookup_candidates.is_some_and(|candidates| {
            candidates < u64::try_from(selected.len()).unwrap_or(u64::MAX)
        }) {
            anyhow::bail!("lookup-only candidate count is smaller than the bounded query result")
        }
        Ok(GeopackageQueryProfile {
            receipt,
            upstream_lookup_and_geometry_decode_microseconds,
            logical_decode_microseconds,
            canonicalization_microseconds,
            total_viewport_microseconds,
            lookup_only_microseconds,
            upstream_features,
            lookup_candidates,
            candidate_geometry_blob_bytes,
            cull_rejected_features,
            layer_counts,
        })
    }

    fn lookup_only(&self, query: Query) -> anyhow::Result<(u64, u64)> {
        let mut statement = self.package.connection().prepare(
            "SELECT r.id, length(c.geom) \
             FROM rtree_context_geom AS r \
             JOIN context AS c ON c.fid = r.id \
             WHERE r.minx <= ?1 AND r.maxx >= ?2 \
               AND r.miny <= ?3 AND r.maxy >= ?4 \
               AND (c.zoom_level IS NULL OR c.zoom_level = ?5) \
             ORDER BY r.id",
        )?;
        let mut rows = statement.query(rusqlite::params![
            query.east,
            query.west,
            query.north,
            query.south,
            i64::from(query.zoom),
        ])?;
        let mut ids = BTreeSet::new();
        let mut blob_bytes = 0_u64;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            if !ids.insert(id) {
                anyhow::bail!("lookup-only R-tree returned duplicate row identity {id}")
            }
            let bytes: i64 = row.get(1)?;
            blob_bytes = blob_bytes
                .checked_add(u64::try_from(bytes)?)
                .ok_or_else(|| anyhow::anyhow!("lookup-only geometry bytes overflow"))?;
        }
        Ok((u64::try_from(ids.len())?, blob_bytes))
    }

    /// Probes one read-only SQLite policy invariant on an already admitted file.
    pub fn probe_policy(&self, action: SqlitePolicyAction) -> anyhow::Result<PolicyProbeReceipt> {
        let connection = self.package.connection();
        let (blocked, observation) = match action {
            SqlitePolicyAction::QueryOnlyWrite => (
                connection
                    .execute(
                        "UPDATE context SET display_class = display_class WHERE 0",
                        [],
                    )
                    .is_err(),
                "write_statement_refused",
            ),
            SqlitePolicyAction::Attach => (
                connection
                    .execute_batch("ATTACH DATABASE ':memory:' AS eew_fault_probe")
                    .is_err(),
                "attach_refused",
            ),
            SqlitePolicyAction::WritableSchema => {
                let request_failed = connection
                    .execute_batch("PRAGMA writable_schema = ON")
                    .is_err();
                let observed: i64 =
                    connection.query_row("PRAGMA writable_schema", [], |row| row.get(0))?;
                (
                    request_failed || observed == 0,
                    "writable_schema_remained_disabled",
                )
            }
            SqlitePolicyAction::JournalWal => {
                let result = connection.query_row("PRAGMA journal_mode = WAL", [], |row| {
                    row.get::<_, String>(0)
                });
                let blocked = match result {
                    Ok(mode) => !mode.eq_ignore_ascii_case("wal"),
                    Err(_) => true,
                };
                (blocked, "wal_mode_not_entered")
            }
            SqlitePolicyAction::LoadExtension => {
                match connection.query_row("SELECT load_extension('eew_missing')", [], |_| Ok(())) {
                    Err(error) => {
                        let message = error.to_string().to_ascii_lowercase();
                        if message.contains("not authorized") {
                            (true, "load_extension_not_authorized")
                        } else if message.contains("no such function") {
                            (true, "load_extension_function_unavailable")
                        } else {
                            (false, "load_extension_reached_loader")
                        }
                    }
                    Ok(()) => (false, "load_extension_succeeded"),
                }
            }
        };
        Ok(PolicyProbeReceipt {
            action,
            blocked,
            observation,
        })
    }
}

fn elapsed_microseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// Dynamic policy checks that must remain blocked on an admitted archive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SqlitePolicyAction {
    /// A DML statement under `query_only`.
    QueryOnlyWrite,
    /// ATTACH under an exact zero attached-database limit.
    Attach,
    /// Enabling writable schema under defensive mode.
    WritableSchema,
    /// Entering WAL mode on the immutable connection.
    JournalWal,
    /// Calling the dynamically loaded extension SQL function.
    LoadExtension,
}

impl SqlitePolicyAction {
    /// Frozen ordered policy probes.
    pub const ALL: [Self; 5] = [
        Self::QueryOnlyWrite,
        Self::Attach,
        Self::WritableSchema,
        Self::JournalWal,
        Self::LoadExtension,
    ];

    /// Stable machine name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QueryOnlyWrite => "query_only_write",
            Self::Attach => "attach",
            Self::WritableSchema => "writable_schema",
            Self::JournalWal => "journal_wal",
            Self::LoadExtension => "load_extension",
        }
    }

    /// Parses a frozen machine name.
    pub fn parse(value: &str) -> anyhow::Result<Self> {
        Self::ALL
            .into_iter()
            .find(|action| action.as_str() == value)
            .ok_or_else(|| anyhow::anyhow!("unknown SQLite policy probe {value}"))
    }
}

/// Result of one dynamic policy check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PolicyProbeReceipt {
    /// Attempted policy action.
    pub action: SqlitePolicyAction,
    /// Whether SQLite refused or neutralized it.
    pub blocked: bool,
    /// Stable observation identity.
    pub observation: &'static str,
}

/// Writes a deterministic GeoPackage 1.4 feature/R-tree candidate.
pub fn build(path: &Path, features: &[LogicalFeature]) -> anyhow::Result<()> {
    if path.exists() {
        anyhow::bail!("refusing to clobber existing GeoPackage {}", path.display())
    }
    drop(File::options().write(true).create_new(true).open(path)?);
    let package = GeoPackage::create(path)?;
    let schema = TableSchemaBuilder::new(TABLE_NAME)
        .identifier("EEW EXP-0006 context")
        .description("Deterministic offline vector-context comparison fixture")
        .column(ColumnSpec::new("feature_id", ColumnType::Text(None)).not_null())
        .column(ColumnSpec::new("logical_layer", ColumnType::Text(None)).not_null())
        .column(ColumnSpec::new("zoom_level", ColumnType::Integer))
        .column(ColumnSpec::new("display_class", ColumnType::Integer).not_null())
        .column(ColumnSpec::new("attributes_json", ColumnType::Text(None)).not_null())
        .geometry(GeometrySpec::new(GeometryType::Geometry, 4326))
        .spatial_index(true);
    let layer = package.create_layer(&schema)?;
    let rows = features
        .iter()
        .enumerate()
        .map(|(index, feature)| {
            let zoom = feature
                .zoom
                .map_or(Value::Null, |value| Value::Integer(i64::from(value)));
            let fid = i64::try_from(index)?
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("GeoPackage feature ID overflow"))?;
            Ok(NewFeature::new(
                feature.geometry.clone(),
                vec![
                    Value::Text(feature.id.clone()),
                    Value::Text(feature.layer.clone()),
                    zoom,
                    Value::Integer(i64::from(feature.display_class)),
                    Value::Text(serde_json::to_string(&feature.attributes)?),
                ],
            )
            .with_fid(fid))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let written = layer.write_all(rows, 0)?;
    if written.len() != features.len() {
        anyhow::bail!("GeoPackage writer returned an incomplete feature-id sequence")
    }
    drop(layer);
    package.connection().execute(
        "UPDATE gpkg_contents SET last_change = ?1 WHERE table_name = ?2",
        (FIXED_LAST_CHANGE, TABLE_NAME),
    )?;
    package
        .connection()
        .execute_batch("PRAGMA journal_mode = DELETE; PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
    package.close()?;
    let length = std::fs::metadata(path)?.len();
    if length > u64::try_from(MAX_PACKAGE_BYTES)? {
        anyhow::bail!("GeoPackage exceeds registered package ceiling")
    }
    Ok(())
}

fn decode_feature(feature: geopackage::Feature) -> anyhow::Result<LogicalFeature> {
    let blob = feature
        .geometry_bytes()
        .ok_or_else(|| anyhow::anyhow!("GeoPackage context feature has NULL geometry"))?;
    if blob.len() > MAX_ITEM_BYTES {
        anyhow::bail!("GeoPackage geometry BLOB exceeds registered ceiling")
    }
    preflight_gpkg_geometry(blob)?;
    let geometry = feature
        .geometry()?
        .and_then(|geometry| geometry.to_geo())
        .ok_or_else(|| anyhow::anyhow!("GeoPackage geometry cannot convert to geo-types"))?;
    let id = text_value(&feature, "feature_id")?.to_owned();
    let layer = text_value(&feature, "logical_layer")?.to_owned();
    let zoom = match feature.value("zoom_level") {
        Some(ValueRef::Null) => None,
        Some(ValueRef::Integer(value)) => Some(u8::try_from(value)?),
        _ => anyhow::bail!("GeoPackage zoom_level has an invalid storage type"),
    };
    let display_class = match feature.value("display_class") {
        Some(ValueRef::Integer(value)) => u8::try_from(value)?,
        _ => anyhow::bail!("GeoPackage display_class has an invalid storage type"),
    };
    let attributes: BTreeMap<String, String> =
        serde_json::from_str(text_value(&feature, "attributes_json")?)?;
    Ok(LogicalFeature {
        id,
        layer,
        zoom,
        display_class,
        geometry,
        attributes,
    })
}

fn text_value<'a>(feature: &'a geopackage::Feature, name: &str) -> anyhow::Result<&'a str> {
    match feature.value(name) {
        Some(ValueRef::Text(value)) if value.len() <= 16 * 1024 => Ok(value),
        _ => anyhow::bail!("GeoPackage text column {name} is missing, invalid, or oversized"),
    }
}

fn enforce_decoded_limits(features: &[LogicalFeature]) -> anyhow::Result<()> {
    let points = features.iter().try_fold(0_usize, |sum, feature| {
        sum.checked_add(feature.point_count())
            .ok_or_else(|| anyhow::anyhow!("GeoPackage point count overflow"))
    })?;
    if points > MAX_POINTS_PER_ITEM {
        anyhow::bail!("GeoPackage decoded points exceed registered ceiling")
    }
    Ok(())
}

fn enforce_unique_ids(features: &[LogicalFeature]) -> anyhow::Result<()> {
    let mut ids = BTreeSet::new();
    for feature in features {
        if !ids.insert(feature.id.as_str()) {
            anyhow::bail!("GeoPackage contains duplicate logical feature identity")
        }
    }
    Ok(())
}

fn check_cancel(cancel_at: Option<OpenCheckpoint>, observed: OpenCheckpoint) -> anyhow::Result<()> {
    if cancel_at == Some(observed) {
        return Err(OpenCancelled {
            checkpoint: observed,
        }
        .into());
    }
    Ok(())
}

fn apply_hardening(connection: &Connection) -> anyhow::Result<()> {
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL, false)?;
    connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)?;
    for (limit, value) in [
        (Limit::SQLITE_LIMIT_LENGTH, 32 * 1024 * 1024),
        (Limit::SQLITE_LIMIT_SQL_LENGTH, 64 * 1024),
        (Limit::SQLITE_LIMIT_COLUMN, 64),
        (Limit::SQLITE_LIMIT_EXPR_DEPTH, 64),
        (Limit::SQLITE_LIMIT_COMPOUND_SELECT, 8),
        (Limit::SQLITE_LIMIT_VDBE_OP, 1_000_000),
        (Limit::SQLITE_LIMIT_FUNCTION_ARG, 16),
        (Limit::SQLITE_LIMIT_ATTACHED, 0),
        (Limit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, 1024),
        (Limit::SQLITE_LIMIT_VARIABLE_NUMBER, 64),
        (Limit::SQLITE_LIMIT_TRIGGER_DEPTH, 0),
        (Limit::SQLITE_LIMIT_WORKER_THREADS, 0),
    ] {
        let _prior = connection.set_limit(limit, value)?;
    }
    connection.execute_batch(
        "PRAGMA query_only = ON; \
         PRAGMA trusted_schema = OFF; \
         PRAGMA cell_size_check = ON; \
         PRAGMA mmap_size = 0; \
         PRAGMA temp_store = MEMORY;",
    )?;
    Ok(())
}

fn whitelist_schema(connection: &Connection) -> anyhow::Result<usize> {
    let mut statement = connection.prepare(
        "SELECT type, name, tbl_name, coalesce(sql, '') FROM sqlite_schema \
         WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut count = 0_usize;
    for row in rows {
        let (kind, name, table, sql) = row?;
        count = count
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("schema object count overflow"))?;
        if count > 64 || sql.len() > 16 * 1024 {
            anyhow::bail!("GeoPackage schema exceeds the registered narrow profile")
        }
        let expected = expected_schema_hash(&kind, &name, &table).ok_or_else(|| {
            anyhow::anyhow!("unrecognized GeoPackage schema object {kind} {name}")
        })?;
        if sha256(sql.as_bytes()) != expected {
            anyhow::bail!("GeoPackage schema object {kind} {name} differs from the frozen DDL")
        }
    }
    if count != 16 {
        anyhow::bail!("GeoPackage schema object count differs from the frozen profile")
    }
    Ok(count)
}

fn preflight_all_geometry_blobs(connection: &Connection) -> anyhow::Result<u64> {
    let mut statement = connection.prepare("SELECT geom FROM context ORDER BY fid")?;
    let mut rows = statement.query([])?;
    let mut count = 0_u64;
    while let Some(row) = rows.next()? {
        count = count
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("GeoPackage geometry count overflow"))?;
        if count > u64::try_from(MAX_FEATURES_PER_ITEM)? {
            anyhow::bail!("GeoPackage geometry count exceeds registered ceiling")
        }
        let blob = match row.get_ref(0)? {
            rusqlite::types::ValueRef::Blob(blob) => blob,
            _ => anyhow::bail!("GeoPackage context row has NULL or non-BLOB geometry"),
        };
        preflight_gpkg_geometry(blob)?;
    }
    if count == 0 {
        anyhow::bail!("GeoPackage context table has no geometry rows")
    }
    Ok(count)
}

fn expected_schema_hash(kind: &str, name: &str, table: &str) -> Option<&'static str> {
    Some(match (kind, name, table) {
        ("table", "context", "context") => {
            "890c90d3707aa40fff5846c92ab2c9e5b3743be1c8ebc506ec96aff333f5a48f"
        }
        ("table", "gpkg_contents", "gpkg_contents") => {
            "9479cc1782813f7c0113d86a13c969a85b0cc15914d7d3d478f426eb915f19f3"
        }
        ("table", "gpkg_extensions", "gpkg_extensions") => {
            "4e3882feb8a025042c8d3f6c7920896c1b845da865e2ebaa79981e51fb4107ed"
        }
        ("table", "gpkg_geometry_columns", "gpkg_geometry_columns") => {
            "ec39f6738a3830acfae82c71458cd825ca115c9b24d934422a8b1bbba900464f"
        }
        ("table", "gpkg_spatial_ref_sys", "gpkg_spatial_ref_sys") => {
            "2273631c65ccbb73913914a018b998b183bc2ea7b358851b6e4a7f1f4c67a838"
        }
        ("table", "rtree_context_geom", "rtree_context_geom") => {
            "91ad7ecc9d263224294c70e8e69db07dc59b088d0f04a375ab4899f163fdda54"
        }
        ("table", "rtree_context_geom_node", "rtree_context_geom_node") => {
            "cacd62bcc7627808e2b1d8e51ffc2008bd8ba56cbd9b5d77de06de88b66a29d7"
        }
        ("table", "rtree_context_geom_parent", "rtree_context_geom_parent") => {
            "35e789b0c00723a2afd3cd604ac2eb7e601a1b93d44f619457021bb6ef590378"
        }
        ("table", "rtree_context_geom_rowid", "rtree_context_geom_rowid") => {
            "cb9d34f0c8ca79b924c848c34897b7543ebf843e47dc53b0bed3174e8d0c0511"
        }
        ("trigger", "rtree_context_geom_delete", "context") => {
            "024fb29716f92c0f5596f79586bee0dac41099ee5dabad313a7a69d133fbb550"
        }
        ("trigger", "rtree_context_geom_insert", "context") => {
            "3d4646d162298b7cba12ddce0c8af5058a8b62ce9c6a2f0c0aba32d878ce3710"
        }
        ("trigger", "rtree_context_geom_update2", "context") => {
            "4fa5bf52af963ee2397fee04d4d8de464a616b2d31d0c06c07af99da7103a161"
        }
        ("trigger", "rtree_context_geom_update4", "context") => {
            "ffac0a75bd3f9d9e0c61fdbc71895b8220a7f03709f8bc520fb1792788a37a0f"
        }
        ("trigger", "rtree_context_geom_update5", "context") => {
            "64afc645f28b6a6cafed76c8ec88690f2260ef76d011c7dca886d0cc934b80ad"
        }
        ("trigger", "rtree_context_geom_update6", "context") => {
            "135e09a0509c78e18e872a588f17b99092454dbd73b380a4f38a8f30fe0cb956"
        }
        ("trigger", "rtree_context_geom_update7", "context") => {
            "c53fc85b99d60ae278c2d8d49a4008033fed97857bc960ee12d6fecbdacefbaf"
        }
        _ => return None,
    })
}

fn validate_catalog(connection: &Connection) -> anyhow::Result<()> {
    let contents: (String, String, String, String, String, i32) = connection.query_row(
        "SELECT table_name, data_type, identifier, description, last_change, srs_id \
         FROM gpkg_contents",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )?;
    let contents_count: i64 =
        connection.query_row("SELECT count(*) FROM gpkg_contents", [], |row| row.get(0))?;
    if contents_count != 1
        || contents
            != (
                "context".to_owned(),
                "features".to_owned(),
                "EEW EXP-0006 context".to_owned(),
                "Deterministic offline vector-context comparison fixture".to_owned(),
                FIXED_LAST_CHANGE.to_owned(),
                4326,
            )
    {
        anyhow::bail!("GeoPackage contents catalogue differs from the frozen profile")
    }

    let geometry: (String, String, String, i32, i32, i32) = connection.query_row(
        "SELECT table_name, column_name, geometry_type_name, srs_id, z, m \
         FROM gpkg_geometry_columns",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )?;
    let geometry_count: i64 =
        connection.query_row("SELECT count(*) FROM gpkg_geometry_columns", [], |row| {
            row.get(0)
        })?;
    if geometry_count != 1
        || geometry
            != (
                "context".to_owned(),
                "geom".to_owned(),
                "GEOMETRY".to_owned(),
                4326,
                0,
                0,
            )
    {
        anyhow::bail!("GeoPackage geometry catalogue differs from the frozen profile")
    }

    let extension: (String, String, String, String, String) = connection.query_row(
        "SELECT table_name, column_name, extension_name, definition, scope \
         FROM gpkg_extensions",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    let extension_count: i64 =
        connection.query_row("SELECT count(*) FROM gpkg_extensions", [], |row| row.get(0))?;
    if extension_count != 1
        || extension
            != (
                "context".to_owned(),
                "geom".to_owned(),
                "gpkg_rtree_index".to_owned(),
                "http://www.geopackage.org/spec140/#extension_rtree".to_owned(),
                "write-only".to_owned(),
            )
    {
        anyhow::bail!("GeoPackage extension catalogue differs from the frozen profile")
    }

    let srs_4326: (String, i32, String, i32) = connection.query_row(
        "SELECT srs_name, srs_id, organization, organization_coordsys_id \
         FROM gpkg_spatial_ref_sys WHERE srs_id = 4326",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let srs_count: i64 =
        connection.query_row("SELECT count(*) FROM gpkg_spatial_ref_sys", [], |row| {
            row.get(0)
        })?;
    if srs_count != 3 || srs_4326 != ("WGS 84 geodetic".to_owned(), 4326, "EPSG".to_owned(), 4326) {
        anyhow::bail!("GeoPackage SRS catalogue differs from the frozen profile")
    }
    Ok(())
}

fn pragma_bool(connection: &Connection, name: &str) -> anyhow::Result<bool> {
    let sql = match name {
        "query_only" => "PRAGMA query_only",
        "trusted_schema" => "PRAGMA trusted_schema",
        _ => anyhow::bail!("unregistered pragma receipt field"),
    };
    let value: i64 = connection.query_row(sql, [], |row| row.get(0))?;
    Ok(value != 0)
}

/// Validates the SQLite header and exact page extent before SQLite sees bytes.
pub fn preflight_sqlite_header(bytes: &[u8]) -> Result<(), PreflightError> {
    if bytes.len() > MAX_PACKAGE_BYTES {
        return Err(limit("GeoPackage bytes", bytes.len(), MAX_PACKAGE_BYTES));
    }
    if bytes.len() < 100 || bytes.get(..16) != Some(b"SQLite format 3\0") {
        return Err(invalid(
            "SQLite header",
            "missing magic or truncated header",
        ));
    }
    let page_raw = u16::from_be_bytes([bytes[16], bytes[17]]);
    let page_size = if page_raw == 1 {
        65_536_usize
    } else {
        usize::from(page_raw)
    };
    if !(512..=65_536).contains(&page_size) || !page_size.is_power_of_two() {
        return Err(invalid("SQLite page size", "page size is invalid"));
    }
    if bytes[18] != 1 || bytes[19] != 1 || bytes[20] != 0 || bytes[21..24] != [64, 32, 32] {
        return Err(invalid(
            "SQLite file profile",
            "WAL/reserved-byte/payload-fraction profile is unsupported",
        ));
    }
    let pages = u32::from_be_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]);
    let declared = usize::try_from(pages)
        .ok()
        .and_then(|pages| pages.checked_mul(page_size))
        .ok_or_else(|| invalid("SQLite page count", "page extent overflows"))?;
    if declared != bytes.len() {
        return Err(invalid(
            "SQLite page count",
            "declared pages do not equal exact file length",
        ));
    }
    let encoding = u32::from_be_bytes([bytes[56], bytes[57], bytes[58], bytes[59]]);
    let user_version = u32::from_be_bytes([bytes[60], bytes[61], bytes[62], bytes[63]]);
    let application_id = u32::from_be_bytes([bytes[68], bytes[69], bytes[70], bytes[71]]);
    if encoding != 1 || user_version != 10_400 || application_id != 0x4750_4b47 {
        return Err(invalid(
            "GeoPackage identity",
            "UTF-8/application_id/user_version profile mismatch",
        ));
    }
    Ok(())
}

/// Bounded GPB/WKB structural walk that runs before `wkb` can allocate.
pub fn preflight_gpkg_geometry(bytes: &[u8]) -> Result<(), PreflightError> {
    if bytes.len() > MAX_ITEM_BYTES {
        return Err(limit(
            "GeoPackage geometry bytes",
            bytes.len(),
            MAX_ITEM_BYTES,
        ));
    }
    if bytes.len() < 8 || bytes.get(..2) != Some(b"GP") || bytes[2] != 0 {
        return Err(invalid("GeoPackageBinary header", "invalid magic/version"));
    }
    let flags = bytes[3];
    if flags & 0b1100_0000 != 0 || flags & 0b0010_0000 != 0 || flags & 0b0001_0000 != 0 {
        return Err(invalid(
            "GeoPackageBinary flags",
            "reserved, extended, or empty geometries are unsupported",
        ));
    }
    let little = flags & 1 == 1;
    let srs = read_i32(&bytes[4..8], little)?;
    if srs != 4326 {
        return Err(invalid(
            "GeoPackageBinary SRS",
            "only EPSG:4326 is admitted",
        ));
    }
    let envelope_doubles = match (flags >> 1) & 0b111 {
        0 => 0,
        1 => 4,
        2 | 3 => 6,
        4 => 8,
        _ => {
            return Err(invalid(
                "GeoPackageBinary envelope",
                "invalid envelope indicator",
            ));
        }
    };
    let body_offset = 8_usize
        .checked_add(envelope_doubles * 8)
        .ok_or_else(|| invalid("GeoPackageBinary envelope", "offset overflow"))?;
    if body_offset > bytes.len() {
        return Err(invalid("GeoPackageBinary envelope", "truncated envelope"));
    }
    let mut envelope_values = Vec::with_capacity(envelope_doubles);
    for chunk in bytes[8..body_offset].chunks_exact(8) {
        let value = read_f64(chunk, little)?;
        if !value.is_finite() {
            return Err(invalid(
                "GeoPackageBinary envelope",
                "non-finite envelope value",
            ));
        }
        envelope_values.push(value);
    }
    if let [min_x, max_x, min_y, max_y, ..] = envelope_values.as_slice()
        && (*min_x > *max_x
            || *min_y > *max_y
            || *min_x < -180.0
            || *max_x > 180.0
            || *min_y < -90.0
            || *max_y > 90.0)
    {
        return Err(invalid(
            "GeoPackageBinary envelope",
            "XY envelope is unordered or outside EPSG:4326",
        ));
    }
    let mut walker = WkbWalker {
        bytes,
        cursor: body_offset,
        points: 0,
        parts: 0,
        bounds: None,
    };
    let _root = walker.geometry(0, None)?;
    if walker.cursor != bytes.len() {
        return Err(invalid("WKB body", "trailing bytes after exact geometry"));
    }
    if let ([min_x, max_x, min_y, max_y, ..], Some(observed)) =
        (envelope_values.as_slice(), walker.bounds)
        && [*min_x, *max_x, *min_y, *max_y] != observed
    {
        return Err(invalid(
            "GeoPackageBinary envelope",
            "declared envelope differs from exact WKB bounds",
        ));
    }
    Ok(())
}

struct WkbWalker<'a> {
    bytes: &'a [u8],
    cursor: usize,
    points: usize,
    parts: usize,
    bounds: Option<[f64; 4]>,
}

impl WkbWalker<'_> {
    fn geometry(
        &mut self,
        depth: usize,
        expected_base: Option<u32>,
    ) -> Result<u32, PreflightError> {
        if depth > MAX_WKB_DEPTH {
            return Err(limit("WKB nesting depth", depth, MAX_WKB_DEPTH));
        }
        self.parts = self
            .parts
            .checked_add(1)
            .ok_or_else(|| invalid("WKB parts", "count overflow"))?;
        if self.parts > MAX_WKB_PARTS {
            return Err(limit("WKB parts", self.parts, MAX_WKB_PARTS));
        }
        let order = self.byte()?;
        let little = match order {
            0 => false,
            1 => true,
            _ => return Err(invalid("WKB byte order", "invalid byte-order marker")),
        };
        let raw_type = self.u32(little)?;
        let (base, dimensions) = match raw_type {
            1..=7 => (raw_type, 2_usize),
            1001..=1007 | 2001..=2007 => (raw_type % 1000, 3),
            3001..=3007 => (raw_type % 1000, 4),
            _ => return Err(invalid("WKB geometry type", "unsupported type code")),
        };
        if expected_base.is_some_and(|expected| expected != base) {
            return Err(invalid("WKB collection member", "member type mismatch"));
        }
        match base {
            1 => self.coordinates(1, dimensions, little)?,
            2 => {
                let count = self.count(little)?;
                if count < 2 {
                    return Err(invalid("WKB LineString", "fewer than two coordinates"));
                }
                self.coordinates(count, dimensions, little)?;
            }
            3 => {
                let rings = self.count(little)?;
                if rings == 0 {
                    return Err(invalid("WKB Polygon", "polygon has no rings"));
                }
                for _ in 0..rings {
                    let count = self.count(little)?;
                    if count < 4 {
                        return Err(invalid(
                            "WKB Polygon",
                            "ring has fewer than four coordinates",
                        ));
                    }
                    let first = self.coordinate(dimensions, little)?;
                    for _ in 1..count - 1 {
                        let _ = self.coordinate(dimensions, little)?;
                    }
                    let last = self.coordinate(dimensions, little)?;
                    if first != last {
                        return Err(invalid("WKB Polygon", "ring is not exactly closed"));
                    }
                }
            }
            4..=7 => {
                let count = self.count(little)?;
                if count == 0 {
                    return Err(invalid("WKB collection", "empty collection is unsupported"));
                }
                let expected = match base {
                    4 => Some(1),
                    5 => Some(2),
                    6 => Some(3),
                    7 => None,
                    _ => None,
                };
                for _ in 0..count {
                    let _ = self.geometry(depth + 1, expected)?;
                }
            }
            _ => return Err(invalid("WKB geometry type", "unsupported base type")),
        }
        Ok(base)
    }

    fn count(&mut self, little: bool) -> Result<usize, PreflightError> {
        let count = usize::try_from(self.u32(little)?)
            .map_err(|_| invalid("WKB element count", "count does not fit this process"))?;
        if count > MAX_WKB_PARTS {
            return Err(limit("WKB element count", count, MAX_WKB_PARTS));
        }
        Ok(count)
    }

    fn coordinates(
        &mut self,
        count: usize,
        dimensions: usize,
        little: bool,
    ) -> Result<(), PreflightError> {
        for _ in 0..count {
            let _ = self.coordinate(dimensions, little)?;
        }
        Ok(())
    }

    fn coordinate(&mut self, dimensions: usize, little: bool) -> Result<[u64; 2], PreflightError> {
        self.points = self
            .points
            .checked_add(1)
            .ok_or_else(|| invalid("WKB points", "count overflow"))?;
        if self.points > MAX_POINTS_PER_ITEM {
            return Err(limit("WKB points", self.points, MAX_POINTS_PER_ITEM));
        }
        let start = self.cursor;
        let bytes = dimensions
            .checked_mul(8)
            .ok_or_else(|| invalid("WKB coordinate", "byte count overflow"))?;
        self.advance(bytes)?;
        let x = self.read_coordinate_bits(start, little)?;
        let y = self.read_coordinate_bits(start + 8, little)?;
        for offset in (0..dimensions).map(|dimension| start + dimension * 8) {
            let value = f64::from_bits(self.read_coordinate_bits(offset, little)?);
            if !value.is_finite() {
                return Err(invalid("WKB coordinate", "non-finite coordinate"));
            }
        }
        let x_value = f64::from_bits(x);
        let y_value = f64::from_bits(y);
        if !(-180.0..=180.0).contains(&x_value) || !(-90.0..=90.0).contains(&y_value) {
            return Err(invalid(
                "WKB coordinate",
                "XY coordinate is outside EPSG:4326",
            ));
        }
        self.bounds = Some(self.bounds.map_or(
            [x_value, x_value, y_value, y_value],
            |[min_x, max_x, min_y, max_y]| {
                [
                    min_x.min(x_value),
                    max_x.max(x_value),
                    min_y.min(y_value),
                    max_y.max(y_value),
                ]
            },
        ));
        Ok([x, y])
    }

    fn read_coordinate_bits(&self, offset: usize, little: bool) -> Result<u64, PreflightError> {
        let range = self
            .bytes
            .get(offset..offset.saturating_add(8))
            .ok_or_else(|| invalid("WKB coordinate", "truncated coordinate"))?;
        let word: [u8; 8] = range
            .try_into()
            .map_err(|_| invalid("WKB coordinate", "truncated coordinate"))?;
        Ok(if little {
            u64::from_le_bytes(word)
        } else {
            u64::from_be_bytes(word)
        })
    }

    fn byte(&mut self) -> Result<u8, PreflightError> {
        let value = *self
            .bytes
            .get(self.cursor)
            .ok_or_else(|| invalid("WKB body", "truncated byte"))?;
        self.cursor = self.cursor.saturating_add(1);
        Ok(value)
    }

    fn u32(&mut self, little: bool) -> Result<u32, PreflightError> {
        let range = self
            .bytes
            .get(self.cursor..self.cursor.saturating_add(4))
            .ok_or_else(|| invalid("WKB body", "truncated u32"))?;
        let word: [u8; 4] = range
            .try_into()
            .map_err(|_| invalid("WKB body", "truncated u32"))?;
        self.cursor = self.cursor.saturating_add(4);
        Ok(if little {
            u32::from_le_bytes(word)
        } else {
            u32::from_be_bytes(word)
        })
    }

    fn advance(&mut self, length: usize) -> Result<(), PreflightError> {
        let end = self
            .cursor
            .checked_add(length)
            .ok_or_else(|| invalid("WKB body", "range overflow"))?;
        if end > self.bytes.len() {
            return Err(invalid("WKB body", "truncated range"));
        }
        self.cursor = end;
        Ok(())
    }
}

fn read_i32(bytes: &[u8], little: bool) -> Result<i32, PreflightError> {
    let word: [u8; 4] = bytes
        .try_into()
        .map_err(|_| invalid("GeoPackageBinary integer", "truncated i32"))?;
    Ok(if little {
        i32::from_le_bytes(word)
    } else {
        i32::from_be_bytes(word)
    })
}

fn read_f64(bytes: &[u8], little: bool) -> Result<f64, PreflightError> {
    let word: [u8; 8] = bytes
        .try_into()
        .map_err(|_| invalid("GeoPackageBinary float", "truncated f64"))?;
    Ok(if little {
        f64::from_le_bytes(word)
    } else {
        f64::from_be_bytes(word)
    })
}

fn invalid(field: &'static str, reason: &'static str) -> PreflightError {
    PreflightError::Invalid { field, reason }
}

fn limit(resource: &'static str, observed: usize, maximum: usize) -> PreflightError {
    PreflightError::Limit {
        resource,
        observed: u64::try_from(observed).unwrap_or(u64::MAX),
        maximum: u64::try_from(maximum).unwrap_or(u64::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malicious_collection_count_is_rejected_before_wkb() {
        let mut blob = vec![b'G', b'P', 0, 1];
        blob.extend_from_slice(&4326_i32.to_le_bytes());
        blob.push(1);
        blob.extend_from_slice(&7_u32.to_le_bytes());
        blob.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(preflight_gpkg_geometry(&blob).is_err());
    }

    #[test]
    fn synthetic_geopackage_is_deterministic_and_round_trips() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let first = directory.path().join("first.gpkg");
        let second = directory.path().join("second.gpkg");
        let features = crate::fixture::synthetic_features()?;
        build(&first, &features)?;
        build(&second, &features)?;
        assert_eq!(std::fs::read(&first)?, std::fs::read(&second)?);
        let archive = GeopackageArchive::open(&first)?;
        assert_eq!(archive.all_features()?.len(), features.len());
        Ok(())
    }
}
