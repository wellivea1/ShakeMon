//! The authoritative current-product store.
//!
//! One current revision per stable product identity, and every rule that makes
//! that meaningful: revisions only move forward, a product identity never
//! changes what kind of thing it is, and a terminal product is not quietly
//! revived. There is no second store for the UI — a view that could disagree
//! with the backend about what is current would eventually be believed.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use crate::{
    envelope::{EnvelopeError, Lifecycle, Operation, ProductEnvelope, ProductKind},
    identity::{OpaqueId, Revision, Sequence},
    journal::{JournalError, PreparedJournalEntry, RevisionJournal},
};

/// Why a mutation was refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum StoreError {
    #[error("a staged store batch is already open")]
    BatchAlreadyOpen,
    #[error("no staged store batch is open")]
    BatchNotOpen,
    #[error("staged store batch failed and must be aborted")]
    BatchFailed,
    #[error("staged store batch exceeds its {maximum} mutation limit")]
    BatchMutationLimit { maximum: usize },
    #[error("staged store batch exceeds its {maximum} serialized product byte limit")]
    BatchByteLimit { maximum: usize },
    #[error("initial products require an empty journal")]
    InitialJournalNotEmpty,
    #[error("initial products repeat identity {product_id}")]
    DuplicateInitialProduct { product_id: OpaqueId },
    #[error("product {product_id} revision {observed} does not advance from {current}")]
    RevisionNotAdvancing {
        product_id: OpaqueId,
        current: Revision,
        observed: Revision,
    },
    #[error("product {product_id} is {current:?} and cannot be revised")]
    TerminalProduct {
        product_id: OpaqueId,
        current: Lifecycle,
    },
    #[error("product {product_id} is {current:?}, not {observed:?}")]
    ProductKindChanged {
        product_id: OpaqueId,
        current: ProductKind,
        observed: ProductKind,
    },
    #[error("product {product_id} payload schema is {current}, not {observed}")]
    PayloadSchemaChanged {
        product_id: OpaqueId,
        current: String,
        observed: String,
    },
    #[error("{operation:?} names product {product_id}, which does not exist")]
    UnknownProduct {
        operation: Operation,
        product_id: OpaqueId,
    },
    #[error("a repeated revision of {product_id} carries different content")]
    ConflictingDuplicate { product_id: OpaqueId },
    #[error("{operation:?} cannot carry a {lifecycle:?} product")]
    OperationLifecycleMismatch {
        operation: Operation,
        lifecycle: Lifecycle,
    },
    #[error("an existing active product must be finalized with finalize, not upsert")]
    FinalizedByUpsert,
    #[error("envelope: {0}")]
    Envelope(#[from] EnvelopeError),
    #[error("journal: {0}")]
    Journal(#[from] JournalError),
}

/// What happened to the store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Applied {
    /// The mutation was recorded at this sequence.
    Recorded(Sequence),
    /// An exact repeat of what the store already holds; nothing changed.
    ///
    /// Idempotency is a protocol requirement, not a convenience: a client that
    /// retries after a timeout must not double-apply, and a producer that
    /// resends after a reconnect must not create a phantom revision.
    AlreadyPresent,
}

/// One product identity's current state.
#[derive(Clone, Debug, PartialEq)]
struct CurrentProduct {
    envelope: Arc<ProductEnvelope>,
    sequence: Sequence,
    encoded_bytes: usize,
}

/// The backend's authoritative view of every product.
#[derive(Debug)]
pub struct ProductStore {
    current: BTreeMap<OpaqueId, CurrentProduct>,
    product_bytes: usize,
    journal: RevisionJournal,
    batch: Option<Batch>,
}

#[derive(Debug)]
struct Batch {
    updates: BTreeMap<OpaqueId, CurrentProduct>,
    product_bytes: usize,
    entries: VecDeque<PreparedJournalEntry>,
    update_bytes: BTreeMap<OpaqueId, usize>,
    journal_bytes: usize,
    mutations: usize,
    bytes: usize,
    maximum_mutations: usize,
    maximum_bytes: usize,
    sequence: Sequence,
    failed: bool,
}

impl ProductStore {
    /// Import validated current envelopes at a fresh journal boundary. This
    /// retains terminal state without inventing prior mutations or tombstones.
    pub fn with_initial_products(
        journal: RevisionJournal,
        products: Vec<ProductEnvelope>,
    ) -> Result<Self, StoreError> {
        if journal.last_sequence() != Sequence::ORIGIN {
            return Err(StoreError::InitialJournalNotEmpty);
        }
        let mut store = Self::new(journal);
        for envelope in products {
            envelope.validate()?;
            let id = envelope.product_id.clone();
            if store.current.contains_key(&id) {
                return Err(StoreError::DuplicateInitialProduct { product_id: id });
            }
            let encoded_bytes = serde_json::to_vec(&envelope)
                .map_err(|_| JournalError::EntryEncoding)?
                .len();
            store.product_bytes = store
                .product_bytes
                .checked_add(encoded_bytes)
                .ok_or(JournalError::EntryEncoding)?;
            store.current.insert(
                id,
                CurrentProduct {
                    envelope: Arc::new(envelope),
                    sequence: store.journal.last_sequence(),
                    encoded_bytes,
                },
            );
        }
        Ok(store)
    }

    /// Opens an empty store over one journal.
    #[must_use]
    pub const fn new(journal: RevisionJournal) -> Self {
        Self {
            current: BTreeMap::new(),
            product_bytes: 0,
            journal,
            batch: None,
        }
    }

    #[must_use]
    pub const fn journal(&self) -> &RevisionJournal {
        &self.journal
    }

    /// Fork one committed cut for a bounded replay worker. Immutable envelope
    /// bodies and journal entries are shared; each branch owns its mutations,
    /// sequence, retention and accounting. Prospective batches cannot escape.
    ///
    /// # Errors
    /// Returns [`StoreError::BatchAlreadyOpen`] while a batch is open.
    pub fn fork_committed(&self) -> Result<Self, StoreError> {
        if self.batch.is_some() {
            return Err(StoreError::BatchAlreadyOpen);
        }
        Ok(Self {
            current: self.current.clone(),
            product_bytes: self.product_bytes,
            journal: self.journal.clone(),
            batch: None,
        })
    }

    pub fn limit_retained_journal_bytes(&mut self, maximum: usize) -> Result<(), StoreError> {
        if self.batch.is_some() {
            return Err(StoreError::BatchAlreadyOpen);
        }
        self.journal.limit_retained_bytes(maximum)?;
        Ok(())
    }

    /// The sequence the store is currently coherent at.
    #[must_use]
    pub const fn sequence(&self) -> Sequence {
        match &self.batch {
            Some(batch) => batch.sequence,
            None => self.journal.last_sequence(),
        }
    }

    /// How many product identities the store knows, current or terminal.
    #[must_use]
    pub fn len(&self) -> usize {
        self.current.len()
            + self.batch.as_ref().map_or(0, |batch| {
                batch
                    .updates
                    .keys()
                    .filter(|id| !self.current.contains_key(*id))
                    .count()
            })
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Exact JSON envelope bytes in the current or prospective product cut.
    /// Snapshot headers, array separators and publication reserves are separate.
    #[must_use]
    pub fn encoded_product_bytes(&self) -> usize {
        self.batch
            .as_ref()
            .map_or(self.product_bytes, |batch| batch.product_bytes)
    }

    fn revised_product_bytes(
        &self,
        product_id: &OpaqueId,
        encoded_bytes: usize,
    ) -> Result<usize, StoreError> {
        let previous = self
            .batch
            .as_ref()
            .and_then(|batch| batch.updates.get(product_id))
            .or_else(|| self.current.get(product_id))
            .map_or(0, |held| held.encoded_bytes);
        self.encoded_product_bytes()
            .checked_sub(previous)
            .and_then(|bytes| bytes.checked_add(encoded_bytes))
            .ok_or_else(|| JournalError::EntryEncoding.into())
    }

    /// One product's current envelope, whatever its lifecycle.
    #[must_use]
    pub fn get(&self, product_id: &OpaqueId) -> Option<&ProductEnvelope> {
        self.batch
            .as_ref()
            .and_then(|batch| batch.updates.get(product_id))
            .or_else(|| self.current.get(product_id))
            .map(|held| held.envelope.as_ref())
    }

    /// Every product the store holds, in identity order.
    ///
    /// Terminal products are included. A snapshot that dropped them would
    /// leave a reconnecting client unable to explain why something it had
    /// disappeared.
    #[must_use]
    pub fn products(&self) -> Vec<&ProductEnvelope> {
        let Some(batch) = &self.batch else {
            return self
                .current
                .values()
                .map(|held| held.envelope.as_ref())
                .collect();
        };
        // Merge two ordered views; original envelopes remain borrowed.
        let mut original = self.current.iter().peekable();
        let mut proposed = batch.updates.iter().peekable();
        let mut products = Vec::with_capacity(self.len());
        while let (Some((old_id, _)), Some((new_id, _))) = (original.peek(), proposed.peek()) {
            match old_id.cmp(new_id) {
                std::cmp::Ordering::Less => {
                    products.extend(original.next().map(|(_, p)| p.envelope.as_ref()))
                }
                std::cmp::Ordering::Equal => {
                    original.next();
                    products.extend(proposed.next().map(|(_, p)| p.envelope.as_ref()));
                }
                std::cmp::Ordering::Greater => {
                    products.extend(proposed.next().map(|(_, p)| p.envelope.as_ref()))
                }
            }
        }
        products.extend(original.map(|(_, p)| p.envelope.as_ref()));
        products.extend(proposed.map(|(_, p)| p.envelope.as_ref()));
        products
    }

    /// Every product still presented as current.
    #[must_use]
    pub fn current_products(&self) -> Vec<&ProductEnvelope> {
        self.products()
            .into_iter()
            .filter(|envelope| envelope.lifecycle.is_current())
            .collect()
    }

    /// Applies one mutation, journalling it when it changes anything.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] naming the rule that refused it.
    pub fn apply(
        &mut self,
        operation: Operation,
        envelope: ProductEnvelope,
    ) -> Result<Applied, StoreError> {
        let result = self.prepare_mutation(operation, envelope);
        if result.is_err()
            && let Some(batch) = &mut self.batch
        {
            batch.failed = true;
        }
        result
    }

    fn prepare_mutation(
        &mut self,
        operation: Operation,
        envelope: ProductEnvelope,
    ) -> Result<Applied, StoreError> {
        if self.batch.as_ref().is_some_and(|batch| batch.failed) {
            return Err(StoreError::BatchFailed);
        }
        envelope.validate()?;

        if !operation.permits_lifecycle(envelope.lifecycle) {
            return Err(StoreError::OperationLifecycleMismatch {
                operation,
                lifecycle: envelope.lifecycle,
            });
        }

        if let Some(held) = self.get(&envelope.product_id) {
            // A product identity that changes kind is not one product with a
            // new shape, it is two products sharing a name, and every consumer
            // keyed on that name would be silently wrong.
            if held.product_kind != envelope.product_kind {
                return Err(StoreError::ProductKindChanged {
                    product_id: envelope.product_id.clone(),
                    current: held.product_kind,
                    observed: envelope.product_kind,
                });
            }
            if held.payload_schema_version != envelope.payload_schema_version {
                return Err(StoreError::PayloadSchemaChanged {
                    product_id: envelope.product_id.clone(),
                    current: held.payload_schema_version.clone(),
                    observed: envelope.payload_schema_version.clone(),
                });
            }
            if envelope.revision == held.revision {
                // The same revision twice. Identical content is the retry case
                // and is harmless; different content means two producers
                // disagree about what revision N was, and that must not be
                // resolved by whichever arrived second.
                return if *held == envelope {
                    Ok(Applied::AlreadyPresent)
                } else {
                    Err(StoreError::ConflictingDuplicate {
                        product_id: envelope.product_id,
                    })
                };
            }
            if envelope.revision < held.revision {
                return Err(StoreError::RevisionNotAdvancing {
                    product_id: envelope.product_id.clone(),
                    current: held.revision,
                    observed: envelope.revision,
                });
            }
            if !held.lifecycle.accepts_revision() {
                return Err(StoreError::TerminalProduct {
                    product_id: envelope.product_id.clone(),
                    current: held.lifecycle,
                });
            }
            if operation == Operation::Upsert && envelope.lifecycle == Lifecycle::Final {
                return Err(StoreError::FinalizedByUpsert);
            }
        } else if !matches!(operation, Operation::Upsert) {
            // Finalizing, cancelling, or expiring something that was never
            // published would create a tombstone for a product no client ever
            // saw.
            return Err(StoreError::UnknownProduct {
                operation,
                product_id: envelope.product_id,
            });
        }

        if let Some(batch) = &self.batch
            && batch.mutations >= batch.maximum_mutations
        {
            return Err(StoreError::BatchMutationLimit {
                maximum: batch.maximum_mutations,
            });
        }
        let prepared = self
            .journal
            .prepare_append(self.sequence(), operation, envelope.clone())?;
        let encoded_bytes = prepared.bytes;
        let product_bytes = self.revised_product_bytes(&envelope.product_id, encoded_bytes)?;
        if let Some(batch) = &mut self.batch {
            let bytes = batch
                .bytes
                .saturating_sub(*batch.update_bytes.get(&envelope.product_id).unwrap_or(&0))
                .checked_add(prepared.bytes)
                .filter(|bytes| *bytes <= batch.maximum_bytes)
                .ok_or(StoreError::BatchByteLimit {
                    maximum: batch.maximum_bytes,
                })?;
            if prepared.bytes > batch.maximum_bytes {
                return Err(StoreError::BatchByteLimit {
                    maximum: batch.maximum_bytes,
                });
            }
            let journal_bytes = batch
                .journal_bytes
                .checked_add(prepared.bytes)
                .ok_or(JournalError::EntryEncoding)?;
            // The committed journal may temporarily contain its old tail and
            // this bounded append; validate their worst-case addition now.
            self.journal
                .retained_bytes()
                .checked_add(journal_bytes)
                .ok_or(JournalError::EntryEncoding)?;
            let sequence = prepared.entry.sequence;
            batch
                .update_bytes
                .insert(envelope.product_id.clone(), prepared.bytes);
            batch.updates.insert(
                envelope.product_id.clone(),
                CurrentProduct {
                    envelope: Arc::new(envelope),
                    sequence,
                    encoded_bytes,
                },
            );
            batch.entries.push_back(prepared);
            batch.journal_bytes = journal_bytes;
            batch.mutations += 1;
            while batch.journal_bytes > batch.maximum_bytes {
                if let Some(retired) = batch.entries.pop_front() {
                    batch.journal_bytes -= retired.bytes;
                }
            }
            batch.bytes = bytes;
            batch.product_bytes = product_bytes;
            batch.sequence = sequence;
            return Ok(Applied::Recorded(sequence));
        }
        self.journal
            .retained_bytes()
            .checked_add(prepared.bytes)
            .ok_or(JournalError::EntryEncoding)?;
        let sequence = prepared.entry.sequence;
        self.journal.commit_prepared(prepared);
        self.current.insert(
            envelope.product_id.clone(),
            CurrentProduct {
                envelope: Arc::new(envelope),
                sequence,
                encoded_bytes,
            },
        );
        self.product_bytes = product_bytes;
        Ok(Applied::Recorded(sequence))
    }

    /// Stage a bounded write set while getters expose the prospective products.
    /// The retained journal remains unchanged until commit. On a preparation
    /// error the caller must abort; no fallible work belongs after commit.
    pub fn begin_batch(
        &mut self,
        maximum_mutations: usize,
        maximum_bytes: usize,
    ) -> Result<(), StoreError> {
        if self.batch.is_some() {
            return Err(StoreError::BatchAlreadyOpen);
        }
        self.batch = Some(Batch {
            updates: BTreeMap::new(),
            product_bytes: self.product_bytes,
            entries: VecDeque::new(),
            update_bytes: BTreeMap::new(),
            journal_bytes: 0,
            mutations: 0,
            bytes: 0,
            maximum_mutations,
            maximum_bytes,
            sequence: self.journal.last_sequence(),
            failed: false,
        });
        Ok(())
    }

    /// Verify that a prepared cut can commit before an external persistence effect.
    pub fn validate_batch_commit(&self) -> Result<(), StoreError> {
        let batch = self.batch.as_ref().ok_or(StoreError::BatchNotOpen)?;
        if batch.failed {
            return Err(StoreError::BatchFailed);
        }
        Ok(())
    }

    /// Commit only the staged identities and prevalidated journal entries.
    pub fn commit_batch(&mut self) -> Result<(), StoreError> {
        self.commit_batch_cut(false)
    }

    /// Deliver a presentation cut directly, without retaining its display
    /// bodies in general catch-up. Earlier history becomes unavailable whole.
    pub fn commit_batch_retiring_history(&mut self) -> Result<(), StoreError> {
        self.commit_batch_cut(true)
    }

    fn commit_batch_cut(&mut self, retire_history: bool) -> Result<(), StoreError> {
        self.validate_batch_commit()?;
        let batch = self.batch.take().ok_or(StoreError::BatchNotOpen)?;
        self.product_bytes = batch.product_bytes;
        for (id, product) in batch.updates {
            self.current.insert(id, product);
        }
        if retire_history {
            self.journal.retire_presentation_cut(batch.sequence);
            return Ok(());
        }
        if let Some(first) = batch.entries.front() {
            self.journal
                .retire_prepared_prefix(first.entry.previous_sequence);
        }
        for entry in batch.entries {
            self.journal.commit_prepared(entry);
        }
        Ok(())
    }

    /// Discard a prospective write set without changing the retained state.
    pub fn abort_batch(&mut self) {
        self.batch = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{Applied, ProductStore, StoreError};
    use crate::{
        envelope::{
            BuildIdentity, Lifecycle, Operation, PRODUCT_ENVELOPE_SCHEMA, ProducerIdentity,
            ProductEnvelope, ProductKind,
        },
        hash::Sha256Hex,
        identity::{OpaqueId, Revision},
        journal::RevisionJournal,
    };

    fn id(value: &str) -> OpaqueId {
        OpaqueId::new("test", value).expect("valid identifier")
    }

    fn assert_cached_bytes_match_json(store: &ProductStore) {
        let expected: usize = store
            .products()
            .into_iter()
            .map(|product| serde_json::to_vec(product).expect("JSON").len())
            .sum();
        assert_eq!(store.encoded_product_bytes(), expected);
    }

    #[test]
    fn committed_fork_keeps_branch_revisions_retention_and_failures_private() {
        let mut owner = store();
        owner
            .apply(Operation::Upsert, envelope("a", 1, Lifecycle::Active))
            .expect("initial");
        let original_products: Vec<_> = owner.products().into_iter().cloned().collect();
        let original_sequence = owner.sequence();
        let original_bytes = owner.journal().retained_bytes();
        let mut fork = owner.fork_committed().expect("committed fork");
        assert_eq!(fork.products(), owner.products());
        assert_eq!(
            fork.journal()
                .entries_after(crate::Sequence::ORIGIN)
                .expect("fork entries"),
            owner
                .journal()
                .entries_after(crate::Sequence::ORIGIN)
                .expect("owner entries")
        );
        fork.limit_retained_journal_bytes(original_bytes + 1)
            .expect("byte bound");
        fork.apply(Operation::Upsert, envelope("a", 2, Lifecycle::Active))
            .expect("branch revision");
        assert_eq!(owner.sequence(), original_sequence);
        assert_eq!(
            owner.products().into_iter().cloned().collect::<Vec<_>>(),
            original_products
        );
        assert_eq!(owner.journal().retained_bytes(), original_bytes);
        assert!(!fork.journal().can_catch_up_from(crate::Sequence::ORIGIN));
        assert!(owner.journal().can_catch_up_from(crate::Sequence::ORIGIN));
        fork.begin_batch(1, 100_000).expect("batch");
        fork.apply(Operation::Upsert, envelope("a", 3, Lifecycle::Active))
            .expect("prospective");
        assert!(matches!(
            fork.fork_committed(),
            Err(StoreError::BatchAlreadyOpen)
        ));
        assert!(
            fork.apply(Operation::Upsert, envelope("b", 1, Lifecycle::Active))
                .is_err()
        );
        fork.abort_batch();
        assert_eq!(fork.get(&id("a")).expect("a").revision.get(), 2);
        assert_cached_bytes_match_json(&fork);
        assert_cached_bytes_match_json(&owner);
        owner
            .apply(Operation::Upsert, envelope("a", 4, Lifecycle::Active))
            .expect("owner revision");
        assert_eq!(fork.get(&id("a")).expect("a").revision.get(), 2);
    }

    #[test]
    fn cached_product_bytes_follow_staged_revisions_and_whole_cut_commit() {
        let mut store = store();
        assert_cached_bytes_match_json(&store);
        store
            .apply(Operation::Upsert, envelope("a", 1, Lifecycle::Active))
            .expect("initial");
        store
            .apply(Operation::Upsert, envelope("c", 1, Lifecycle::Active))
            .expect("unchanged");
        assert_cached_bytes_match_json(&store);
        let original_sequence = store.journal().last_sequence();
        store.begin_batch(4, 100_000).expect("batch");
        let mut revised = envelope("a", 2, Lifecycle::Active);
        revised.payload = serde_json::json!({"text": "測定 \"\\\n", "negative_zero": -0.0});
        store
            .apply(Operation::Upsert, revised.clone())
            .expect("revision");
        assert_cached_bytes_match_json(&store);
        let first_bytes = store.encoded_product_bytes();
        assert_eq!(
            store.apply(Operation::Upsert, revised).expect("duplicate"),
            Applied::AlreadyPresent
        );
        assert_eq!(store.encoded_product_bytes(), first_bytes);
        store
            .apply(Operation::Upsert, envelope("a", 3, Lifecycle::Active))
            .expect("same ID again");
        store
            .apply(Operation::Upsert, envelope("b", 1, Lifecycle::Active))
            .expect("new ID");
        assert_cached_bytes_match_json(&store);
        assert_eq!(store.journal().last_sequence(), original_sequence);
        store.commit_batch_retiring_history().expect("whole cut");
        assert!(store.journal().is_empty());
        assert_cached_bytes_match_json(&store);
        let final_product = envelope("b", 2, Lifecycle::Final);
        store
            .apply(Operation::Finalize, final_product)
            .expect("terminal");
        assert_cached_bytes_match_json(&store);
    }

    #[test]
    fn cached_product_bytes_import_and_abort_preserve_original_and_terminal_cut() {
        let original = envelope("a", 1, Lifecycle::Active);
        let terminal = envelope("t", 1, Lifecycle::Final);
        let mut store = ProductStore::with_initial_products(
            RevisionJournal::new(id("service.1"), id("epoch.1"), 16).expect("journal"),
            vec![original.clone(), terminal],
        )
        .expect("import");
        assert_cached_bytes_match_json(&store);
        let original_bytes = store.encoded_product_bytes();
        store.begin_batch(2, 100_000).expect("batch");
        store
            .apply(Operation::Upsert, envelope("b", 1, Lifecycle::Active))
            .expect("staged");
        assert_cached_bytes_match_json(&store);
        let mut conflicting = original.clone();
        conflicting.payload = serde_json::json!({"conflict": true});
        assert!(store.apply(Operation::Upsert, conflicting).is_err());
        assert!(matches!(store.commit_batch(), Err(StoreError::BatchFailed)));
        store.abort_batch();
        assert_eq!(store.encoded_product_bytes(), original_bytes);
        assert_eq!(store.get(&id("a")), Some(&original));
        assert!(store.get(&id("b")).is_none());
        assert_cached_bytes_match_json(&store);
    }

    #[test]
    fn cached_product_bytes_overflow_refuses_before_store_or_journal_mutation() {
        let mut store = store();
        store.product_bytes = usize::MAX;
        assert!(matches!(
            store.apply(Operation::Upsert, envelope("a", 1, Lifecycle::Active)),
            Err(StoreError::Journal(crate::JournalError::EntryEncoding))
        ));
        assert!(store.is_empty());
        assert!(store.journal().is_empty());
        assert_eq!(store.sequence(), crate::Sequence::ORIGIN);
    }

    #[test]
    fn staged_view_borrows_unchanged_products_and_commits_only_accepted_revisions() {
        let mut store = store();
        let a = envelope("a", 1, Lifecycle::Active);
        let c = envelope("c", 1, Lifecycle::Active);
        store.apply(Operation::Upsert, a).expect("a");
        store.apply(Operation::Upsert, c).expect("c");
        let original_sequence = store.sequence();
        let original_c = std::ptr::from_ref(store.get(&id("c")).expect("c"));
        let original_component = store.get(&id("c")).expect("c").producer.component.as_ptr();
        store.begin_batch(2, 100_000).expect("batch");
        let revised = envelope("a", 2, Lifecycle::Active);
        let b = envelope("b", 1, Lifecycle::Active);
        store
            .apply(Operation::Upsert, revised.clone())
            .expect("revision");
        assert_eq!(
            store
                .apply(Operation::Upsert, revised.clone())
                .expect("retry"),
            Applied::AlreadyPresent
        );
        store.apply(Operation::Upsert, b).expect("new product");
        assert_eq!(store.journal().last_sequence(), original_sequence);
        assert_eq!(store.sequence().get(), original_sequence.get() + 2);
        assert_eq!(store.get(&id("a")), Some(&revised));
        assert_eq!(
            std::ptr::from_ref(store.get(&id("c")).expect("borrowed c")),
            original_c
        );
        assert_eq!(
            store
                .products()
                .iter()
                .map(|p| p.product_id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert!(matches!(
            store.limit_retained_journal_bytes(1),
            Err(StoreError::BatchAlreadyOpen)
        ));
        store.commit_batch().expect("commit");
        assert_eq!(store.journal().last_sequence(), store.sequence());
        assert_eq!(
            store
                .journal()
                .entries_after(original_sequence)
                .expect("entries")
                .len(),
            2
        );
        assert_eq!(
            store
                .get(&id("c"))
                .expect("unchanged c")
                .producer
                .component
                .as_ptr(),
            original_component
        );
    }

    #[test]
    fn mutation_error_latches_batch_and_abort_restores_original_store() {
        let mut store = store();
        store.begin_batch(2, 100_000).expect("batch");
        store
            .apply(Operation::Upsert, envelope("a", 2, Lifecycle::Active))
            .expect("stage");
        assert!(matches!(
            store.apply(Operation::Upsert, envelope("a", 1, Lifecycle::Active)),
            Err(StoreError::RevisionNotAdvancing { .. })
        ));
        assert!(matches!(store.commit_batch(), Err(StoreError::BatchFailed)));
        assert!(matches!(
            store.apply(Operation::Upsert, envelope("b", 1, Lifecycle::Active)),
            Err(StoreError::BatchFailed)
        ));
        assert!(store.journal().is_empty());
        store.abort_batch();
        assert!(store.is_empty());
        assert_eq!(store.sequence(), crate::Sequence::ORIGIN);
    }

    #[test]
    fn staged_count_and_byte_limits_refuse_before_journal_commit() {
        for (count, bytes, expected_count_failure) in [(1, 100_000, true), (2, 1, false)] {
            let mut store = store();
            store.begin_batch(count, bytes).expect("batch");
            let first = store.apply(Operation::Upsert, envelope("a", 1, Lifecycle::Active));
            let failure = if expected_count_failure {
                first.expect("first stage");
                store.apply(Operation::Upsert, envelope("b", 1, Lifecycle::Active))
            } else {
                first
            };
            assert!(matches!(
                failure,
                Err(StoreError::BatchMutationLimit { .. }) | Err(StoreError::BatchByteLimit { .. })
            ));
            assert!(matches!(store.commit_batch(), Err(StoreError::BatchFailed)));
            store.abort_batch();
            assert!(store.is_empty());
            assert_eq!(store.journal().retained_bytes(), 0);
        }
    }

    #[test]
    fn bounded_staged_history_retires_whole_prefix_only_on_commit() {
        let mut store = store();
        let first = envelope("a", 1, Lifecycle::Active);
        let size = serde_json::to_vec(&first).expect("bytes").len();
        store.apply(Operation::Upsert, first).expect("original");
        let original = store
            .journal()
            .entries_after(crate::Sequence::ORIGIN)
            .expect("history")
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        for commit in [false, true] {
            store.begin_batch(3, size).expect("batch");
            for revision in 2..=4 {
                store
                    .apply(
                        Operation::Upsert,
                        envelope("a", revision, Lifecycle::Active),
                    )
                    .expect("bounded stage");
            }
            assert_eq!(
                store
                    .journal()
                    .entries_after(crate::Sequence::ORIGIN)
                    .expect("unchanged history")
                    .into_iter()
                    .cloned()
                    .collect::<Vec<_>>(),
                original
            );
            if commit {
                store.commit_batch().expect("commit");
            } else {
                store.abort_batch();
            }
        }
        assert_eq!(store.sequence().get(), 4);
        assert_eq!(store.journal().len(), 1);
        assert!(matches!(
            store.journal().entries_after(crate::Sequence::new(2)),
            Err(crate::JournalError::BeyondRetention { .. })
        ));
        assert_eq!(
            store
                .journal()
                .entries_after(crate::Sequence::new(3))
                .expect("last entry")[0]
                .product
                .revision
                .get(),
            4
        );
    }

    #[test]
    fn snapshot_bootstrap_retains_terminal_state_without_fake_mutations_and_refuses_duplicates() {
        let terminal = envelope("station.expired", 3, Lifecycle::Expired);
        let active = envelope("station.active", 7, Lifecycle::Active);
        let journal =
            || RevisionJournal::new(id("service.restart"), id("epoch.restart"), 16).unwrap();
        let mut restored =
            ProductStore::with_initial_products(journal(), vec![terminal.clone(), active]).unwrap();
        assert_eq!(restored.sequence(), crate::Sequence::ORIGIN);
        assert_eq!(restored.get(&terminal.product_id), Some(&terminal));
        assert!(matches!(
            restored.apply(
                Operation::Upsert,
                envelope("station.expired", 4, Lifecycle::Active)
            ),
            Err(StoreError::TerminalProduct { .. })
        ));
        restored
            .apply(
                Operation::Upsert,
                envelope("station.active", 8, Lifecycle::Active),
            )
            .unwrap();
        assert_eq!(restored.sequence().get(), 1);
        assert!(matches!(
            ProductStore::with_initial_products(journal(), vec![terminal.clone(), terminal]),
            Err(StoreError::DuplicateInitialProduct { .. })
        ));
    }

    fn envelope(product: &str, revision: u64, lifecycle: Lifecycle) -> ProductEnvelope {
        let now = crate::time::ProtocolTimestamp::parse("2026-08-19T06:50:01Z").expect("valid");
        ProductEnvelope {
            schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
            product_id: id(product),
            product_kind: ProductKind::StationState,
            payload_schema_version: "eew.product.station-state/1".to_owned(),
            revision: Revision::new(revision).expect("positive"),
            lifecycle,
            created_utc: now,
            effective_utc: now,
            expiry_utc: None,
            producer: ProducerIdentity {
                component: "eew-backend".to_owned(),
                build: BuildIdentity {
                    build_id: id("build.test"),
                    commit_sha: "0".repeat(40),
                    version: "0.1.0-dev".to_owned(),
                    target: "x86_64-pc-windows-msvc".to_owned(),
                    dirty: false,
                },
                configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).expect("valid"),
            },
            lineage: Vec::new(),
            status_reason: matches!(lifecycle, Lifecycle::Cancelled | Lifecycle::Expired)
                .then(|| "fixture withdrawal".to_owned()),
            canonical_content: None,
            payload: serde_json::json!({ "state": "reporting" }),
        }
    }

    fn store() -> ProductStore {
        ProductStore::new(
            RevisionJournal::new(id("service.1"), id("epoch.1"), 64).expect("capacity"),
        )
    }

    #[test]
    fn revisions_advance_and_never_go_back() {
        let mut store = store();
        assert!(matches!(
            store.apply(
                Operation::Upsert,
                envelope("station.a", 1, Lifecycle::Active)
            ),
            Ok(Applied::Recorded(_))
        ));
        assert!(matches!(
            store.apply(
                Operation::Upsert,
                envelope("station.a", 2, Lifecycle::Active)
            ),
            Ok(Applied::Recorded(_))
        ));
        assert_eq!(
            store.apply(
                Operation::Upsert,
                envelope("station.a", 1, Lifecycle::Active)
            ),
            Err(StoreError::RevisionNotAdvancing {
                product_id: id("station.a"),
                current: Revision::new(2).expect("positive"),
                observed: Revision::FIRST,
            })
        );
    }

    #[test]
    fn an_exact_duplicate_is_idempotent_and_a_conflicting_one_is_not() {
        let mut store = store();
        let first = envelope("station.a", 1, Lifecycle::Active);
        store
            .apply(Operation::Upsert, first.clone())
            .expect("accepted");
        assert_eq!(
            store.apply(Operation::Upsert, first),
            Ok(Applied::AlreadyPresent)
        );
        // Same revision, different content. Accepting whichever arrived last
        // would make the store's answer depend on network timing.
        let mut conflicting = envelope("station.a", 1, Lifecycle::Active);
        conflicting.payload = serde_json::json!({ "state": "silent" });
        assert_eq!(
            store.apply(Operation::Upsert, conflicting),
            Err(StoreError::ConflictingDuplicate {
                product_id: id("station.a")
            })
        );
    }

    #[test]
    fn one_identity_keeps_one_kind_and_one_payload_schema() {
        let mut store = store();
        store
            .apply(
                Operation::Upsert,
                envelope("station.a", 1, Lifecycle::Active),
            )
            .expect("accepted");

        let mut different_kind = envelope("station.a", 2, Lifecycle::Active);
        different_kind.product_kind = ProductKind::IntensityGrid;
        assert!(matches!(
            store.apply(Operation::Upsert, different_kind),
            Err(StoreError::ProductKindChanged { .. })
        ));

        let mut different_schema = envelope("station.a", 2, Lifecycle::Active);
        different_schema.payload_schema_version = "eew.product.station-state/2".to_owned();
        assert!(matches!(
            store.apply(Operation::Upsert, different_schema),
            Err(StoreError::PayloadSchemaChanged { .. })
        ));
    }

    #[test]
    fn a_cancelled_product_is_retained_and_not_revived() {
        let mut store = store();
        store
            .apply(
                Operation::Upsert,
                envelope("station.a", 1, Lifecycle::Active),
            )
            .expect("accepted");
        store
            .apply(
                Operation::Cancel,
                envelope("station.a", 2, Lifecycle::Cancelled),
            )
            .expect("cancelled");

        // Still there, with its reason, and no longer current. Both halves
        // matter: the map stops showing it, and the operator can still ask why.
        let held = store.get(&id("station.a")).expect("retained");
        assert_eq!(held.lifecycle, Lifecycle::Cancelled);
        assert!(held.status_reason.is_some());
        assert_eq!(store.products().len(), 1);
        assert!(store.current_products().is_empty());

        assert!(matches!(
            store.apply(
                Operation::Upsert,
                envelope("station.a", 3, Lifecycle::Active)
            ),
            Err(StoreError::TerminalProduct {
                current: Lifecycle::Cancelled,
                ..
            })
        ));
    }

    #[test]
    fn a_terminal_operation_needs_a_product_to_act_on() {
        let mut store = store();
        assert!(matches!(
            store.apply(
                Operation::Cancel,
                envelope("station.ghost", 1, Lifecycle::Cancelled)
            ),
            Err(StoreError::UnknownProduct {
                operation: Operation::Cancel,
                ..
            })
        ));
    }

    #[test]
    fn operation_and_lifecycle_must_agree() {
        let mut store = store();
        assert!(matches!(
            store.apply(
                Operation::Cancel,
                envelope("station.a", 1, Lifecycle::Active)
            ),
            Err(StoreError::OperationLifecycleMismatch { .. })
        ));
        assert!(matches!(
            store.apply(
                Operation::Upsert,
                envelope("station.a", 1, Lifecycle::Cancelled)
            ),
            Err(StoreError::OperationLifecycleMismatch { .. })
        ));

        store
            .apply(
                Operation::Upsert,
                envelope("station.a", 1, Lifecycle::Active),
            )
            .expect("active product");
        assert_eq!(
            store.apply(
                Operation::Upsert,
                envelope("station.a", 2, Lifecycle::Final)
            ),
            Err(StoreError::FinalizedByUpsert)
        );
    }

    #[test]
    fn the_store_and_its_journal_agree_on_the_sequence() {
        let mut store = store();
        for revision in 1..=3 {
            store
                .apply(
                    Operation::Upsert,
                    envelope("station.a", revision, Lifecycle::Active),
                )
                .expect("accepted");
        }
        assert_eq!(store.sequence().get(), 3);
        assert_eq!(store.journal().last_sequence().get(), 3);
        // An idempotent repeat records nothing, so the sequence does not move.
        store
            .apply(
                Operation::Upsert,
                envelope("station.a", 3, Lifecycle::Active),
            )
            .expect("idempotent");
        assert_eq!(store.sequence().get(), 3);
    }
}
