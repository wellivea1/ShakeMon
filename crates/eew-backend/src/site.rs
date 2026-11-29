//! Bounded private monitored-site registry and product projection.
//!
//! The registry is mutable local configuration. It is not a station inventory
//! and it is not a scientific ledger. Exact coordinates cross only the local
//! protocol in monitored-site state products. Persistence is optional and
//! explicit; session-only records are never written.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

use eew_domain::ContentHash;
use eew_products::{
    CLAIM_BOUNDARY,
    site::{
        LocationUncertaintyHandling, SITE_IMPACT_UNAVAILABLE_SCHEMA, SiteImpactUnavailable,
        SiteImpactUnavailableReason,
    },
};
use eew_protocol::{
    DeleteMonitoredSite, Lifecycle, LineageKind, LineageReference, MONITORED_SITE_STATE_SCHEMA,
    MonitoredSite, MonitoredSiteDraft, OpaqueId, Operation, PRODUCT_ENVELOPE_SCHEMA,
    ProducerIdentity, ProductEnvelope, ProductKind, ProtocolTimestamp, ReplaceMonitoredSite,
    Revision, Sha256Hex, SitePersistencePolicy,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::identity;

pub mod arrival;
pub(crate) mod motion;
pub mod policy;
pub mod review;

/// Legacy mutable local-file format retained by the current registry reader.
pub const SITE_REGISTRY_SCHEMA: &str = "eew.monitored-site-registry/1";
/// Hard ceiling checked before a registry file is allocated or decoded.
pub const MAX_SITE_REGISTRY_BYTES: u64 = 1_048_576;
/// Marks snapshots that retain only the last committed site configuration.
pub const STORAGE_RECOVERY_QUALIFICATION: &str = "MONITORED-SITE STORAGE OUTCOME UNCERTAIN; SITE PRODUCTS ARE LAST COMMITTED STATE; RESTART AND RELOAD REGISTRY BEFORE CHANGES";

const FIRST_SITE_NUMBER: u64 = 1;

/// Why a registry operation was refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SiteRegistryError {
    #[error("the monitored-site capacity must be positive")]
    ZeroCapacity,
    #[error(
        "monitored-site persistence outcome is uncertain; restart and reload the registry before further changes"
    )]
    RecoveryRequired,
    #[error("the monitored-site capacity {observed} exceeds protocol maximum {maximum}")]
    CapacityAboveProtocolMaximum { observed: u32, maximum: u32 },
    #[error(
        "registry capacity {registry_maximum} differs from protocol capacity {protocol_maximum}"
    )]
    CapacityMismatch {
        registry_maximum: u32,
        protocol_maximum: u32,
    },
    #[error("the monitored-site registry is full at its {maximum} site limit")]
    CapacityExhausted { maximum: u32 },
    #[error("monitored site {site_id} does not exist")]
    NotFound { site_id: OpaqueId },
    #[error("monitored site {site_id} is at revision {observed}, not expected revision {expected}")]
    RevisionMismatch {
        site_id: OpaqueId,
        expected: Revision,
        observed: Revision,
    },
    #[error("the monitored-site identity allocator is exhausted")]
    IdentityExhausted,
    #[error("local-file persistence was requested but no registry path is configured")]
    PersistenceNotConfigured,
    #[error("the monitored-site registry file exceeds its {maximum} byte limit")]
    FileTooLarge { maximum: u64 },
    #[error("the monitored-site registry target must not be a symbolic link")]
    SymbolicLinkRefused,
    #[error("the monitored-site registry file is invalid: {reason}")]
    InvalidStoredRegistry { reason: String },
    #[error("monitored-site {operation} storage failed: {reason}")]
    Storage {
        operation: &'static str,
        reason: String,
    },
    #[error("monitored-site product projection failed: {reason}")]
    Projection { reason: String },
    #[error("monitored site: {0}")]
    Contract(#[from] eew_protocol::SiteContractError),
}

/// Current bounded configuration authority.
#[derive(Clone, Debug)]
pub struct SiteRegistry {
    maximum_sites: u32,
    next_site_number: u64,
    registry_identity: Option<Sha256Hex>,
    sites: BTreeMap<OpaqueId, MonitoredSite>,
    persistence_path: Option<PathBuf>,
    recovery_required: bool,
    #[cfg(test)]
    pub(crate) fail_after_replacement: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "schema_version", deny_unknown_fields)]
enum StoredSiteRegistry {
    #[serde(rename = "eew.monitored-site-registry/1")]
    Legacy {
        next_site_number: u64,
        sites: Vec<MonitoredSite>,
    },
    #[serde(rename = "eew.monitored-site-registry/2")]
    Identified {
        registry_identity: Sha256Hex,
        next_site_number: u64,
        sites: Vec<MonitoredSite>,
    },
}

impl SiteRegistry {
    /// Creates a session-only registry.
    ///
    /// # Errors
    ///
    /// Returns [`SiteRegistryError::ZeroCapacity`] for an unusable bound.
    pub fn ephemeral(maximum_sites: u32) -> Result<Self, SiteRegistryError> {
        if maximum_sites == 0 {
            return Err(SiteRegistryError::ZeroCapacity);
        }
        if maximum_sites > eew_protocol::MAX_PROTOCOL_MONITORED_SITES {
            return Err(SiteRegistryError::CapacityAboveProtocolMaximum {
                observed: maximum_sites,
                maximum: eew_protocol::MAX_PROTOCOL_MONITORED_SITES,
            });
        }
        Ok(Self {
            maximum_sites,
            next_site_number: FIRST_SITE_NUMBER,
            registry_identity: None,
            sites: BTreeMap::new(),
            persistence_path: None,
            recovery_required: false,
            #[cfg(test)]
            fail_after_replacement: false,
        })
    }

    /// Opens a registry backed by one explicit local path.
    ///
    /// A missing file means an empty registry; malformed, oversized, duplicate,
    /// symlinked, or out-of-bound state fails closed.
    ///
    /// # Errors
    ///
    /// Returns [`SiteRegistryError`] when the path cannot be safely admitted.
    pub fn load_local_file(
        path: impl Into<PathBuf>,
        maximum_sites: u32,
    ) -> Result<Self, SiteRegistryError> {
        let path = path.into();
        let mut registry = Self::ephemeral(maximum_sites)?;
        registry.persistence_path = Some(path.clone());
        if !path.exists() {
            return Ok(registry);
        }
        refuse_symlink(&path)?;
        let bytes = read_bounded(&path)?;
        let stored: StoredSiteRegistry = serde_json::from_slice(&bytes).map_err(|error| {
            SiteRegistryError::InvalidStoredRegistry {
                reason: error.to_string(),
            }
        })?;
        registry.admit_stored(stored)?;
        Ok(registry)
    }

    #[must_use]
    pub const fn maximum_sites(&self) -> u32 {
        self.maximum_sites
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.sites.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sites.is_empty()
    }

    #[must_use]
    pub const fn persistence_configured(&self) -> bool {
        self.persistence_path.is_some()
    }

    #[must_use]
    pub(crate) const fn registry_identity(&self) -> Option<Sha256Hex> {
        self.registry_identity
    }

    #[must_use]
    pub fn get(&self, site_id: &OpaqueId) -> Option<&MonitoredSite> {
        self.sites.get(site_id)
    }

    #[must_use]
    pub fn sites(&self) -> Vec<&MonitoredSite> {
        self.sites.values().collect()
    }

    #[must_use]
    pub fn persistent_count(&self) -> usize {
        self.sites
            .values()
            .filter(|site| site.persistence == SitePersistencePolicy::LocalFile)
            .count()
    }

    #[must_use]
    pub fn session_only_count(&self) -> usize {
        self.len().saturating_sub(self.persistent_count())
    }

    /// Allocates and commits one new site.
    ///
    /// Persistence, when configured or required, completes before the current
    /// in-memory registry changes.
    ///
    /// # Errors
    ///
    /// Returns [`SiteRegistryError`] for an invalid draft, exhausted bound or
    /// identity, absent requested persistence, or failed atomic write.
    pub fn create(
        &mut self,
        draft: MonitoredSiteDraft,
        now: ProtocolTimestamp,
    ) -> Result<MonitoredSite, SiteRegistryError> {
        let (candidate, site) = self.prepare_create(draft, now)?;
        self.adopt(candidate)?;
        Ok(site)
    }

    pub(crate) fn prepare_create(
        &self,
        draft: MonitoredSiteDraft,
        now: ProtocolTimestamp,
    ) -> Result<(Self, MonitoredSite), SiteRegistryError> {
        self.require_ready()?;
        draft.validate_current_command()?;
        if self.sites.len()
            >= usize::try_from(self.maximum_sites).map_err(|_| {
                SiteRegistryError::CapacityExhausted {
                    maximum: self.maximum_sites,
                }
            })?
        {
            return Err(SiteRegistryError::CapacityExhausted {
                maximum: self.maximum_sites,
            });
        }
        require_persistence_if_requested(&draft, self.persistence_path.as_deref())?;

        let site_number = self.next_site_number;
        let next_site_number = site_number
            .checked_add(1)
            .ok_or(SiteRegistryError::IdentityExhausted)?;
        let site_id = identity(&format!("site.local.{site_number:020}")).map_err(|error| {
            SiteRegistryError::Projection {
                reason: error.to_string(),
            }
        })?;
        let site = site_from_draft(site_id.clone(), Revision::FIRST, draft, now, now);
        site.validate()?;

        let mut candidate = self.clone();
        candidate.next_site_number = next_site_number;
        if candidate.sites.insert(site_id, site.clone()).is_some() {
            return Err(SiteRegistryError::IdentityExhausted);
        }
        Ok((candidate, site))
    }

    /// Replaces every editable field at an expected revision.
    ///
    /// # Errors
    ///
    /// Returns [`SiteRegistryError`] for missing/stale state, invalid content,
    /// unavailable requested persistence, time regression, or storage failure.
    pub fn replace(
        &mut self,
        request: ReplaceMonitoredSite,
        now: ProtocolTimestamp,
    ) -> Result<MonitoredSite, SiteRegistryError> {
        let (candidate, site) = self.prepare_replace(request, now)?;
        self.adopt(candidate)?;
        Ok(site)
    }

    pub(crate) fn prepare_replace(
        &self,
        request: ReplaceMonitoredSite,
        now: ProtocolTimestamp,
    ) -> Result<(Self, MonitoredSite), SiteRegistryError> {
        self.require_ready()?;
        request.replacement.validate_current_command()?;
        require_persistence_if_requested(&request.replacement, self.persistence_path.as_deref())?;
        let current =
            self.sites
                .get(&request.site_id)
                .ok_or_else(|| SiteRegistryError::NotFound {
                    site_id: request.site_id.clone(),
                })?;
        if current.revision != request.expected_revision {
            return Err(SiteRegistryError::RevisionMismatch {
                site_id: request.site_id,
                expected: request.expected_revision,
                observed: current.revision,
            });
        }
        let revision = current
            .revision
            .next()
            .ok_or(SiteRegistryError::IdentityExhausted)?;
        let replacement = site_from_draft(
            current.site_id.clone(),
            revision,
            request.replacement,
            current.created_utc,
            now,
        );
        replacement.validate()?;

        let mut candidate = self.clone();
        candidate
            .sites
            .insert(replacement.site_id.clone(), replacement.clone());
        Ok((candidate, replacement))
    }

    /// Removes one site at an expected revision.
    ///
    /// The caller rotates the product stream after this succeeds so the prior
    /// coordinate-bearing journal is no longer reachable.
    ///
    /// # Errors
    ///
    /// Returns [`SiteRegistryError`] for missing/stale state or storage failure.
    pub fn delete(
        &mut self,
        request: &DeleteMonitoredSite,
    ) -> Result<MonitoredSite, SiteRegistryError> {
        let (candidate, site) = self.prepare_delete(request)?;
        self.adopt(candidate)?;
        Ok(site)
    }

    pub(crate) fn prepare_delete(
        &self,
        request: &DeleteMonitoredSite,
    ) -> Result<(Self, MonitoredSite), SiteRegistryError> {
        self.require_ready()?;
        let current =
            self.sites
                .get(&request.site_id)
                .ok_or_else(|| SiteRegistryError::NotFound {
                    site_id: request.site_id.clone(),
                })?;
        if current.revision != request.expected_revision {
            return Err(SiteRegistryError::RevisionMismatch {
                site_id: request.site_id.clone(),
                expected: request.expected_revision,
                observed: current.revision,
            });
        }
        let mut candidate = self.clone();
        let removed = candidate.sites.remove(&request.site_id).ok_or_else(|| {
            SiteRegistryError::NotFound {
                site_id: request.site_id.clone(),
            }
        })?;
        Ok((candidate, removed))
    }

    #[must_use]
    pub const fn recovery_required(&self) -> bool {
        self.recovery_required
    }

    pub(crate) fn require_ready(&self) -> Result<(), SiteRegistryError> {
        if self.recovery_required {
            Err(SiteRegistryError::RecoveryRequired)
        } else {
            Ok(())
        }
    }

    pub(crate) fn latch_recovery(&mut self) {
        self.recovery_required = true;
    }

    pub(crate) fn same_configuration(&self, other: &Self) -> bool {
        self.maximum_sites == other.maximum_sites
            && self.next_site_number == other.next_site_number
            && self.registry_identity == other.registry_identity
            && self.sites == other.sites
            && self.persistence_path == other.persistence_path
    }

    fn adopt(&mut self, mut candidate: Self) -> Result<(), SiteRegistryError> {
        if let Err(error) = candidate.persist() {
            self.recovery_required |= candidate.recovery_required;
            return Err(error);
        }
        *self = candidate;
        Ok(())
    }

    fn admit_stored(&mut self, stored: StoredSiteRegistry) -> Result<(), SiteRegistryError> {
        let (next_site_number, entries, registry_identity) = match stored {
            StoredSiteRegistry::Legacy {
                next_site_number,
                sites,
            } => (next_site_number, sites, None),
            StoredSiteRegistry::Identified {
                registry_identity,
                next_site_number,
                sites,
            } => (next_site_number, sites, Some(registry_identity)),
        };
        if registry_identity
            .is_some_and(|pin| pin.content_hash() == ContentHash::from_bytes([0; 32]))
        {
            return Err(SiteRegistryError::InvalidStoredRegistry {
                reason: "registry identity cannot be zero".to_owned(),
            });
        }
        if next_site_number < FIRST_SITE_NUMBER {
            return Err(SiteRegistryError::InvalidStoredRegistry {
                reason: "next_site_number must be positive".to_owned(),
            });
        }
        if entries.len()
            > usize::try_from(self.maximum_sites).map_err(|_| {
                SiteRegistryError::CapacityExhausted {
                    maximum: self.maximum_sites,
                }
            })?
        {
            return Err(SiteRegistryError::CapacityExhausted {
                maximum: self.maximum_sites,
            });
        }
        let mut identities = BTreeSet::new();
        let mut sites = BTreeMap::new();
        let mut largest_number = 0_u64;
        for site in entries {
            site.validate_current_persisted()?;
            if site.persistence != SitePersistencePolicy::LocalFile {
                return Err(SiteRegistryError::InvalidStoredRegistry {
                    reason: "session-only site appeared in the local file".to_owned(),
                });
            }
            if !identities.insert(site.site_id.clone()) {
                return Err(SiteRegistryError::InvalidStoredRegistry {
                    reason: "duplicate site identity".to_owned(),
                });
            }
            let number = allocated_number(&site.site_id).ok_or_else(|| {
                SiteRegistryError::InvalidStoredRegistry {
                    reason: "site identity is not backend allocated".to_owned(),
                }
            })?;
            largest_number = largest_number.max(number);
            sites.insert(site.site_id.clone(), site);
        }
        if next_site_number <= largest_number {
            return Err(SiteRegistryError::InvalidStoredRegistry {
                reason: "next_site_number would reuse an allocated identity".to_owned(),
            });
        }
        self.next_site_number = next_site_number;
        self.registry_identity = registry_identity;
        self.sites = sites;
        Ok(())
    }

    pub(crate) fn persist(&mut self) -> Result<(), SiteRegistryError> {
        self.require_ready()?;
        let Some(path) = self.persistence_path.as_deref() else {
            return Ok(());
        };
        if path.exists() {
            refuse_symlink(path)?;
        }
        let registry_identity = match self.registry_identity {
            Some(identity) => identity,
            None => {
                let mut nonce = [0; 32];
                SystemRandom::new()
                    .fill(&mut nonce)
                    .map_err(|_| SiteRegistryError::Storage {
                        operation: "creating registry identity",
                        reason: "local randomness unavailable".to_owned(),
                    })?;
                Sha256Hex::from_content_hash(ContentHash::from_bytes(Sha256::digest(nonce).into()))
            }
        };
        let stored = StoredSiteRegistry::Identified {
            registry_identity,
            next_site_number: self.next_site_number,
            sites: self
                .sites
                .values()
                .filter(|site| site.persistence == SitePersistencePolicy::LocalFile)
                .cloned()
                .collect(),
        };
        let bytes =
            serde_json::to_vec_pretty(&stored).map_err(|error| SiteRegistryError::Storage {
                operation: "serialization",
                reason: error.to_string(),
            })?;
        if u64::try_from(bytes.len()).map_or(true, |length| length > MAX_SITE_REGISTRY_BYTES) {
            return Err(SiteRegistryError::FileTooLarge {
                maximum: MAX_SITE_REGISTRY_BYTES,
            });
        }

        let parent = usable_parent(path);
        fs::create_dir_all(parent).map_err(|error| SiteRegistryError::Storage {
            operation: "directory creation",
            reason: error.to_string(),
        })?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|error| {
            SiteRegistryError::Storage {
                operation: "temporary-file creation",
                reason: error.to_string(),
            }
        })?;
        temporary
            .write_all(&bytes)
            .and_then(|()| temporary.flush())
            .and_then(|()| temporary.as_file().sync_all())
            .map_err(|error| SiteRegistryError::Storage {
                operation: "temporary-file write",
                reason: error.to_string(),
            })?;
        if let Err(error) = temporary.persist(path) {
            // The replacement boundary may have an uncertain external outcome.
            // Do not retry writes until a fresh process re-reads the registry.
            self.recovery_required = true;
            return Err(SiteRegistryError::Storage {
                operation: "atomic replacement",
                reason: error.error.to_string(),
            });
        }
        #[cfg(test)]
        if self.fail_after_replacement {
            self.recovery_required = true;
            return Err(SiteRegistryError::Storage {
                operation: "atomic replacement",
                reason: "injected lost acknowledgement after actual replacement".to_owned(),
            });
        }
        self.registry_identity = Some(registry_identity);
        Ok(())
    }
}

trait PersistedSiteValidation {
    fn validate_current_persisted(&self) -> Result<(), SiteRegistryError>;
}

impl PersistedSiteValidation for MonitoredSite {
    fn validate_current_persisted(&self) -> Result<(), SiteRegistryError> {
        self.validate()?;
        self.as_draft().validate_current_command()?;
        Ok(())
    }
}

/// Builds both client-visible envelopes for a current site.
///
/// # Errors
///
/// Returns [`SiteRegistryError`] if an identity or payload cannot be projected.
pub fn site_product_envelopes(
    site: &MonitoredSite,
    producer: &ProducerIdentity,
) -> Result<[(Operation, ProductEnvelope); 2], SiteRegistryError> {
    site.validate()?;
    let site_state_id = site_state_product_id(&site.site_id)?;
    let impact_id = site_impact_product_id(&site.site_id)?;
    let site_payload =
        serde_json::to_value(site).map_err(|error| SiteRegistryError::Projection {
            reason: error.to_string(),
        })?;
    let state = ProductEnvelope {
        schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
        product_id: site_state_id.clone(),
        product_kind: ProductKind::MonitoredSiteState,
        payload_schema_version: MONITORED_SITE_STATE_SCHEMA.to_owned(),
        revision: site.revision,
        lifecycle: Lifecycle::Active,
        created_utc: site.updated_utc,
        effective_utc: site.updated_utc,
        expiry_utc: None,
        producer: producer.clone(),
        lineage: Vec::new(),
        status_reason: None,
        canonical_content: None,
        payload: site_payload,
    };

    let unavailable = SiteImpactUnavailable {
        schema_version: SITE_IMPACT_UNAVAILABLE_SCHEMA.to_owned(),
        product_id: impact_id.as_str().to_owned(),
        site_id: site.site_id.as_str().to_owned(),
        site_revision: site.revision.get(),
        reason: if site.active {
            SiteImpactUnavailableReason::NoAuthoritativeSiteImpactProducer
        } else {
            SiteImpactUnavailableReason::SiteInactive
        },
        location_uncertainty_handling:
            LocationUncertaintyHandling::NotEvaluatedBecauseImpactUnavailable,
        qualification: CLAIM_BOUNDARY.to_owned(),
    };
    unavailable
        .validate()
        .map_err(|error| SiteRegistryError::Projection {
            reason: error.to_string(),
        })?;
    let impact = ProductEnvelope {
        schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
        product_id: impact_id,
        product_kind: ProductKind::SiteImpact,
        payload_schema_version: SITE_IMPACT_UNAVAILABLE_SCHEMA.to_owned(),
        revision: site.revision,
        lifecycle: Lifecycle::Active,
        created_utc: site.updated_utc,
        effective_utc: site.updated_utc,
        expiry_utc: None,
        producer: producer.clone(),
        lineage: vec![LineageReference {
            kind: LineageKind::Configuration,
            id: site_state_id,
            sha256: None,
        }],
        status_reason: None,
        canonical_content: None,
        payload: serde_json::to_value(unavailable).map_err(|error| {
            SiteRegistryError::Projection {
                reason: error.to_string(),
            }
        })?,
    };
    state
        .validate()
        .and_then(|()| impact.validate())
        .map_err(|error| SiteRegistryError::Projection {
            reason: error.to_string(),
        })?;
    Ok([(Operation::Upsert, state), (Operation::Upsert, impact)])
}

fn site_from_draft(
    site_id: OpaqueId,
    revision: Revision,
    draft: MonitoredSiteDraft,
    created_utc: ProtocolTimestamp,
    updated_utc: ProtocolTimestamp,
) -> MonitoredSite {
    MonitoredSite {
        schema_version: MONITORED_SITE_STATE_SCHEMA.to_owned(),
        site_id,
        revision,
        label: draft.label,
        latitude_degrees: draft.latitude_degrees,
        longitude_degrees: draft.longitude_degrees,
        elevation_metres: draft.elevation_metres,
        horizontal_uncertainty_metres: draft.horizontal_uncertainty_metres,
        location_source: draft.location_source,
        location_provider: draft.location_provider,
        acquired_utc: draft.acquired_utc,
        persistence: draft.persistence,
        privacy: draft.privacy,
        active: draft.active,
        local_decision_profile_id: draft.local_decision_profile_id,
        created_utc,
        updated_utc,
    }
}

fn require_persistence_if_requested(
    draft: &MonitoredSiteDraft,
    path: Option<&Path>,
) -> Result<(), SiteRegistryError> {
    if draft.persistence == SitePersistencePolicy::LocalFile && path.is_none() {
        return Err(SiteRegistryError::PersistenceNotConfigured);
    }
    Ok(())
}

fn site_state_product_id(site_id: &OpaqueId) -> Result<OpaqueId, SiteRegistryError> {
    identity(&format!("site-state/{}", site_id.as_str())).map_err(|error| {
        SiteRegistryError::Projection {
            reason: error.to_string(),
        }
    })
}

fn site_impact_product_id(site_id: &OpaqueId) -> Result<OpaqueId, SiteRegistryError> {
    identity(&format!("site-impact/{}", site_id.as_str())).map_err(|error| {
        SiteRegistryError::Projection {
            reason: error.to_string(),
        }
    })
}

fn allocated_number(site_id: &OpaqueId) -> Option<u64> {
    site_id
        .as_str()
        .strip_prefix("site.local.")
        .and_then(|number| number.parse().ok())
        .filter(|number| *number >= FIRST_SITE_NUMBER)
}

fn refuse_symlink(path: &Path) -> Result<(), SiteRegistryError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| SiteRegistryError::Storage {
        operation: "metadata read",
        reason: error.to_string(),
    })?;
    if metadata.file_type().is_symlink() {
        return Err(SiteRegistryError::SymbolicLinkRefused);
    }
    Ok(())
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, SiteRegistryError> {
    let file = File::open(path).map_err(|error| SiteRegistryError::Storage {
        operation: "open",
        reason: error.to_string(),
    })?;
    let length = file
        .metadata()
        .map_err(|error| SiteRegistryError::Storage {
            operation: "metadata read",
            reason: error.to_string(),
        })?
        .len();
    if length > MAX_SITE_REGISTRY_BYTES {
        return Err(SiteRegistryError::FileTooLarge {
            maximum: MAX_SITE_REGISTRY_BYTES,
        });
    }
    let capacity = usize::try_from(length).map_err(|_| SiteRegistryError::FileTooLarge {
        maximum: MAX_SITE_REGISTRY_BYTES,
    })?;
    let mut bytes = Vec::with_capacity(capacity);
    file.take(MAX_SITE_REGISTRY_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| SiteRegistryError::Storage {
            operation: "read",
            reason: error.to_string(),
        })?;
    if u64::try_from(bytes.len()).map_or(true, |observed| observed > MAX_SITE_REGISTRY_BYTES) {
        return Err(SiteRegistryError::FileTooLarge {
            maximum: MAX_SITE_REGISTRY_BYTES,
        });
    }
    Ok(bytes)
}

fn usable_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_protocol::{
        LocationSource, SitePrivacyPolicy,
        site::{MAX_HORIZONTAL_UNCERTAINTY_METRES, MONITORED_SITE_STATE_SCHEMA},
    };

    fn at(second: u8) -> ProtocolTimestamp {
        ProtocolTimestamp::parse(&format!("2026-08-24T12:00:{second:02}Z"))
            .expect("valid timestamp")
    }

    fn draft(persistence: SitePersistencePolicy) -> MonitoredSiteDraft {
        MonitoredSiteDraft {
            label: "Private Home".to_owned(),
            latitude_degrees: 35.123_456,
            longitude_degrees: -117.654_321,
            elevation_metres: Some(812.0),
            horizontal_uncertainty_metres: 42.0,
            location_source: LocationSource::MapClick,
            location_provider: None,
            acquired_utc: at(0),
            persistence,
            privacy: SitePrivacyPolicy::PrivateLocalExact,
            active: true,
            local_decision_profile_id: None,
        }
    }

    #[test]
    fn create_replace_and_stale_revision_are_bounded() {
        let mut registry = SiteRegistry::ephemeral(1).expect("registry");
        let created = registry
            .create(draft(SitePersistencePolicy::SessionOnly), at(1))
            .expect("created");
        assert_eq!(created.revision, Revision::FIRST);
        assert_eq!(registry.len(), 1);
        assert!(matches!(
            registry.create(draft(SitePersistencePolicy::SessionOnly), at(2)),
            Err(SiteRegistryError::CapacityExhausted { maximum: 1 })
        ));

        let mut replacement = draft(SitePersistencePolicy::SessionOnly);
        replacement.label = "Updated Home".to_owned();
        replacement.horizontal_uncertainty_metres = MAX_HORIZONTAL_UNCERTAINTY_METRES;
        let replaced = registry
            .replace(
                ReplaceMonitoredSite {
                    site_id: created.site_id.clone(),
                    expected_revision: created.revision,
                    replacement: replacement.clone(),
                },
                at(2),
            )
            .expect("replaced");
        assert_eq!(replaced.revision.get(), 2);
        assert_eq!(replaced.label, "Updated Home");

        let before = registry.get(&created.site_id).cloned();
        let stale = registry.replace(
            ReplaceMonitoredSite {
                site_id: created.site_id.clone(),
                expected_revision: Revision::FIRST,
                replacement,
            },
            at(3),
        );
        assert!(matches!(
            stale,
            Err(SiteRegistryError::RevisionMismatch { .. })
        ));
        assert_eq!(registry.get(&created.site_id).cloned(), before);
    }

    #[test]
    fn persistent_sites_restart_and_session_sites_do_not() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("private-sites.json");
        let mut registry = SiteRegistry::load_local_file(&path, 4).expect("registry");
        let persistent = registry
            .create(draft(SitePersistencePolicy::LocalFile), at(1))
            .expect("persistent created");
        let session = registry
            .create(draft(SitePersistencePolicy::SessionOnly), at(2))
            .expect("session created");
        assert_eq!(registry.persistent_count(), 1);
        assert_eq!(registry.session_only_count(), 1);

        let mut restarted = SiteRegistry::load_local_file(&path, 4).expect("restarted");
        assert!(restarted.get(&persistent.site_id).is_some());
        assert!(restarted.get(&session.site_id).is_none());
        let next = restarted
            .create(draft(SitePersistencePolicy::LocalFile), at(3))
            .expect("next persistent created");
        assert_ne!(next.site_id, persistent.site_id);
        assert_ne!(
            next.site_id, session.site_id,
            "the persisted counter prevents reuse"
        );
    }

    #[test]
    fn registry_identity_survives_restart_and_legacy_is_read_without_writing()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let legacy = root.path().join("legacy-sites.json");
        let replacement = root.path().join("other-sites.json");
        let row = draft(SitePersistencePolicy::LocalFile);
        let first = site_from_draft(
            identity("site.local.00000000000000000001")?,
            Revision::FIRST,
            row.clone(),
            at(1),
            at(1),
        );
        let legacy_bytes = serde_json::to_vec(&StoredSiteRegistry::Legacy {
            next_site_number: 2,
            sites: vec![first.clone()],
        })?;
        fs::write(&legacy, &legacy_bytes)?;
        let mut registry = SiteRegistry::load_local_file(&legacy, 4)?;
        assert_eq!(registry.get(&first.site_id), Some(&first));
        assert_eq!(registry.registry_identity(), None);
        assert_eq!(fs::read(&legacy)?, legacy_bytes);

        // An explicit registry save updates only its stored namespace and new
        // row. The original policy target remains the same revision and body.
        registry.create(row.clone(), at(2))?;
        let pin = registry
            .registry_identity()
            .ok_or("durable registry identity")?;
        let restarted = SiteRegistry::load_local_file(&legacy, 4)?;
        assert_eq!(restarted.registry_identity(), Some(pin));
        assert_eq!(restarted.get(&first.site_id), Some(&first));

        let mut other = SiteRegistry::load_local_file(&replacement, 4)?;
        assert_eq!(other.create(row, at(1))?, first);
        let other_pin = other
            .registry_identity()
            .ok_or("independent registry identity")?;
        assert_ne!(pin, other_pin);
        assert_eq!(
            SiteRegistry::load_local_file(&replacement, 4)?.registry_identity(),
            Some(other_pin)
        );
        Ok(())
    }

    #[test]
    fn deletion_removes_exact_configuration_from_disk() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("private-sites.json");
        let mut registry = SiteRegistry::load_local_file(&path, 4).expect("registry");
        let created = registry
            .create(draft(SitePersistencePolicy::LocalFile), at(1))
            .expect("created");
        let before = fs::read_to_string(&path).expect("stored");
        assert!(before.contains("35.123456"));
        assert!(before.contains("Private Home"));

        registry
            .delete(&DeleteMonitoredSite {
                site_id: created.site_id.clone(),
                expected_revision: created.revision,
            })
            .expect("deleted");
        let after = fs::read_to_string(&path).expect("stored after deletion");
        assert!(!after.contains("35.123456"));
        assert!(!after.contains("Private Home"));
        assert!(registry.get(&created.site_id).is_none());
        let restarted = SiteRegistry::load_local_file(&path, 4).expect("restarted");
        assert!(restarted.is_empty());
    }

    #[test]
    fn failed_atomic_replacement_does_not_mutate_current_registry() {
        let directory = tempfile::tempdir().expect("tempdir");
        let target_is_directory = directory.path().join("target");
        fs::create_dir(&target_is_directory).expect("target directory");
        let registry = SiteRegistry::load_local_file(&target_is_directory, 4)
            .expect_err("a directory is not a registry file");
        // Build a valid registry first, then make its target unreplaceable.
        let path = directory.path().join("private-sites.json");
        let mut valid = SiteRegistry::load_local_file(&path, 4).expect("registry");
        fs::create_dir(&path).expect("directory at target");
        let result = valid.create(draft(SitePersistencePolicy::LocalFile), at(1));
        assert!(matches!(result, Err(SiteRegistryError::Storage { .. })));
        assert!(valid.is_empty());
        assert_eq!(valid.registry_identity(), None);
        // Consume the first error value so the test also checks its redacted
        // representation contains no private input.
        let rendered = registry.to_string();
        assert!(!rendered.contains("Private Home"));
    }

    #[test]
    fn projection_uses_distinct_configuration_and_value_free_impact_kinds() {
        let mut registry = SiteRegistry::ephemeral(2).expect("registry");
        let site = registry
            .create(draft(SitePersistencePolicy::SessionOnly), at(1))
            .expect("created");
        let envelopes =
            site_product_envelopes(&site, &crate::test_support::producer()).expect("projected");
        assert_eq!(envelopes[0].1.product_kind, ProductKind::MonitoredSiteState);
        assert_eq!(
            envelopes[0].1.payload_schema_version,
            MONITORED_SITE_STATE_SCHEMA
        );
        assert_eq!(envelopes[1].1.product_kind, ProductKind::SiteImpact);
        assert_eq!(
            envelopes[1].1.payload_schema_version,
            SITE_IMPACT_UNAVAILABLE_SCHEMA
        );
        assert!(envelopes[1].1.payload.get("value").is_none());
        assert!(envelopes[1].1.payload.get("arrival").is_none());
    }
}
