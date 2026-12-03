//! The local notification router: a consumer of decision products.
//!
//! Campaign section 9.3. The console owns how an alert is *presented* here --
//! whether a desktop notification appears, whether a sound plays, whether the
//! user has acknowledged or snoozed. It owns nothing about whether an alert
//! exists. It may not issue, update, downgrade, cancel, or expire a scientific
//! decision, and there is no code path in this module that could: every state
//! transition below is driven by an envelope the backend published.
//!
//! The router is a pure function of (decision envelopes, local preferences,
//! feed state) to a list of [`Action`]s. No timers, no audio, and no operating
//! system calls live here, which is what makes issue, update, downgrade,
//! cancel, expire, duplicate delivery, reordered delivery, and restart testable
//! without a display or a speaker.
//!
//! **Nothing produces a decision product yet.** This is the seam real ones will
//! arrive through. Local protective alerting stays inert until L1 and the
//! applicable C3 decision profile pass, which [`Gate`] enforces rather than
//! leaves to a comment.

use std::collections::{BTreeMap, BTreeSet};

use eew_protocol::{Lifecycle, OpaqueId, ProductEnvelope, ProductKind, Revision};

/// The label every presentation carries, always.
///
/// Not a preference and not a parameter. A local notification that reached a
/// user without saying what produced it would be indistinguishable from an
/// official warning, which is the single failure this whole project is built to
/// avoid.
pub const EXPERIMENTAL_LABEL: &str = "EXPERIMENTAL — not an official warning";

/// How urgent a decision says it is.
///
/// Ordered, because "downgrade" is only meaningful against an order. The values
/// are the console's reading of a decision payload, not a scale this console
/// defines: an unreadable level is [`None`], never a default.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Level {
    Advisory,
    Watch,
    Warning,
}

impl Level {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "advisory" => Some(Self::Advisory),
            "watch" => Some(Self::Watch),
            "warning" => Some(Self::Warning),
            // An unknown level is refused rather than mapped onto a neighbour.
            // Guessing downwards silences a real alert; guessing upwards raises
            // one nobody issued.
            _ => None,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Advisory => "advisory",
            Self::Watch => "watch",
            Self::Warning => "warning",
        }
    }
}

/// Whether local protective alerting may act at all.
///
/// Closed until L1 and the applicable C3 decision profile pass. While closed
/// the router still runs and still produces its visible state, so the seam is
/// exercised; what it does not do is reach the desktop or the speaker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Gate {
    /// L1 and C3 have not passed. Presentation is confined to this window.
    Inert,
    /// The gates passed and the operator enabled delivery.
    Live,
}

impl Gate {
    /// The only value this build can construct from configuration.
    ///
    /// A constant rather than a setting: there is no gate state to read,
    /// because neither gate has been attempted. When one is, this becomes a
    /// decision with a record behind it rather than a default someone flipped.
    #[must_use]
    pub const fn current() -> Self {
        Self::Inert
    }
}

/// What the user has asked for locally.
///
/// All of it presentation. None of it changes what a decision says.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Preferences {
    pub audio: bool,
    /// Zero silences without disabling: a muted alert still presents visibly.
    pub volume_percent: u8,
    /// Suppresses new sound until this many decisions have been dismissed.
    pub snoozed: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            audio: false,
            volume_percent: 60,
            // Never snoozed by default. A console that started silent would
            // hide the one thing it exists to surface.
            snoozed: false,
        }
    }
}

/// One thing the console should do locally.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    /// Show this decision, replacing any presentation of the same identity.
    ///
    /// Replacement rather than a second notification: five revisions of one
    /// decision are one event, and a stack of five is a user scrolling to find
    /// which is current.
    Present(Presentation),
    /// Stop showing a decision, with the reason the producer gave.
    Withdraw {
        id: OpaqueId,
        reason: String,
        producer: String,
    },
    /// Start a bounded sound.
    StartAudio { id: OpaqueId, volume_percent: u8 },
    /// Stop any sound for this decision.
    StopAudio { id: OpaqueId },
}

/// One decision as the console would show it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Presentation {
    pub id: OpaqueId,
    pub producer: eew_protocol::ProducerIdentity,
    pub revision: Revision,
    pub level: Level,
    pub headline: String,
    /// Always [`EXPERIMENTAL_LABEL`]. A field rather than something the caller
    /// remembers to add.
    pub label: &'static str,
    /// Whether the alert is being shown while its input is not current.
    ///
    /// A stale feed during an active alert is not a reason to withdraw the
    /// alert -- the decision stands until its producer says otherwise -- but a
    /// reader must not take a frozen view for a live one.
    pub feed_stale: bool,
    /// Whether a sound accompanies it, so a non-audio equivalent is always
    /// present rather than assumed.
    pub audible: bool,
}

/// The local notification router.
#[derive(Clone, Debug)]
pub struct Router {
    preferences: Preferences,
    gate: Gate,
    presented: BTreeMap<OpaqueId, Presentation>,
    acknowledged: BTreeSet<OpaqueId>,
    /// The backend identity these presentations belong to.
    ///
    /// A different one means a restart, and presentations from the previous
    /// process describe state that no longer exists.
    service_instance_id: Option<String>,
}

impl Router {
    #[must_use]
    pub fn new(preferences: Preferences) -> Self {
        Self {
            preferences,
            gate: Gate::current(),
            presented: BTreeMap::new(),
            acknowledged: BTreeSet::new(),
            service_instance_id: None,
        }
    }

    #[must_use]
    pub const fn gate(&self) -> Gate {
        self.gate
    }

    /// Changes local presentation preferences.
    ///
    /// Returns the actions that follow: disabling audio stops what is playing.
    /// It never changes what a decision says, only what this machine does about
    /// it.
    #[cfg(test)]
    pub fn set_preferences(&mut self, preferences: Preferences) -> Vec<Action> {
        let silence = !preferences.audio || preferences.snoozed;
        self.preferences = preferences;
        if !silence {
            return Vec::new();
        }
        let mut actions = Vec::new();
        for (id, held) in &mut self.presented {
            if held.audible {
                held.audible = false;
                actions.push(Action::StopAudio { id: id.clone() });
            }
        }
        actions
    }

    /// Marks a decision acknowledged.
    ///
    /// Acknowledgement is local and silences the sound. It does not cancel the
    /// decision, and the presentation stays: a user who has seen a warning has
    /// not made it stop being true.
    pub fn acknowledge(&mut self, id: &OpaqueId) -> Vec<Action> {
        self.acknowledged.insert(id.clone());
        match self.presented.get_mut(id) {
            Some(held) if held.audible => {
                held.audible = false;
                vec![Action::StopAudio { id: id.clone() }]
            }
            _ => Vec::new(),
        }
    }

    /// Whether a decision has been acknowledged locally.
    #[must_use]
    pub fn is_acknowledged(&self, id: &OpaqueId) -> bool {
        self.acknowledged.contains(id)
    }

    /// How many acknowledgements are retained.
    ///
    /// Test-only: it exists so the bound campaign section 11 requires is
    /// asserted rather than argued.
    #[cfg(test)]
    fn acknowledged_len(&self) -> usize {
        self.acknowledged.len()
    }

    /// What the router is showing.
    ///
    /// Test-only: the console keeps its own presentation list, built from the
    /// actions this returns, so a second read of the router's interior would be
    /// a second source of truth for the same thing.
    #[cfg(test)]
    fn presented_ids(&self) -> Vec<&OpaqueId> {
        self.presented.keys().collect()
    }

    /// Applies one coherent set of products.
    ///
    /// Coherent, not incremental: this is the state the backend says is true,
    /// so a decision absent from it was never published rather than withdrawn.
    /// Withdrawal is a lifecycle the producer set, which is why a decision that
    /// simply vanishes produces nothing here.
    pub fn observe(
        &mut self,
        envelopes: &[ProductEnvelope],
        service_instance_id: Option<&str>,
        feed_stale: bool,
    ) -> Vec<Action> {
        let mut actions = Vec::new();

        // A different backend process is not a continuation. Its predecessor's
        // presentations describe decisions that may no longer exist, and
        // keeping them would show a user an alert nobody is maintaining.
        if self.service_instance_id.as_deref() != service_instance_id {
            for (id, held) in std::mem::take(&mut self.presented) {
                if held.audible {
                    actions.push(Action::StopAudio { id: id.clone() });
                }
                actions.push(Action::Withdraw {
                    id,
                    producer: held.producer.component,
                    reason: "the backend restarted".to_owned(),
                });
            }
            self.acknowledged.clear();
            self.service_instance_id = service_instance_id.map(ToOwned::to_owned);
        }

        let mut seen = BTreeSet::new();
        for envelope in envelopes {
            if envelope.product_kind != ProductKind::ExperimentalDecision {
                continue;
            }
            seen.insert(envelope.product_id.clone());
            actions.extend(self.observe_one(envelope, feed_stale));
        }

        // A decision the backend no longer holds at all. Not a withdrawal --
        // nobody said why -- so it is dropped from presentation rather than
        // reported as cancelled, which would attribute a reason to no one.
        let vanished: Vec<_> = self
            .presented
            .keys()
            .filter(|id| !seen.contains(*id))
            .cloned()
            .collect();
        for id in vanished {
            let Some(held) = self.presented.remove(&id) else {
                continue;
            };
            if held.audible {
                actions.push(Action::StopAudio { id: id.clone() });
            }
            actions.push(Action::Withdraw {
                id,
                producer: held.producer.component,
                reason: "the backend no longer holds this decision".to_owned(),
            });
        }

        // An acknowledgement outlives nothing. It means "I have seen this
        // alert", and once the alert is gone there is nothing left to have
        // seen. Retaining them would grow this set for as long as the console
        // ran, which campaign section 11 does not permit, and would silence a
        // decision identity that was re-issued later -- a new event, and one a
        // user has not acknowledged.
        self.acknowledged
            .retain(|id| self.presented.contains_key(id));
        actions
    }

    fn observe_one(&mut self, envelope: &ProductEnvelope, feed_stale: bool) -> Vec<Action> {
        let id = &envelope.product_id;

        if let Some(held) = self.presented.get_mut(id)
            && envelope.revision <= held.revision
        {
            if feed_stale == held.feed_stale || (!feed_stale && envelope.revision < held.revision) {
                return Vec::new();
            }
            // A lagging view can mark a decision stale. Clearing that mark
            // requires its latest revision to be present again.
            held.feed_stale = feed_stale;
            let mut actions = Vec::new();
            if feed_stale && std::mem::take(&mut held.audible) {
                actions.push(Action::StopAudio { id: id.clone() });
            }
            actions.push(Action::Present(held.clone()));
            return actions;
        }

        if !envelope.lifecycle.is_current() {
            let Some(held) = self.presented.remove(id) else {
                return Vec::new();
            };
            let mut actions = Vec::new();
            if held.audible {
                actions.push(Action::StopAudio { id: id.clone() });
            }
            actions.push(Action::Withdraw {
                id: id.clone(),
                producer: envelope.producer.component.clone(),
                reason: envelope.status_reason.clone().unwrap_or_else(|| {
                    match envelope.lifecycle {
                        Lifecycle::Cancelled => "cancelled without a stated reason".to_owned(),
                        _ => "expired without a stated reason".to_owned(),
                    }
                }),
            });
            return actions;
        }

        // A level this console cannot read is not presented. Guessing downwards
        // silences a real alert and guessing upwards raises one nobody issued.
        let Some(level) = envelope
            .payload
            .get("level")
            .and_then(serde_json::Value::as_str)
            .and_then(Level::parse)
        else {
            return Vec::new();
        };
        let headline = envelope
            .payload
            .get("headline")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("A decision was published without a headline.")
            .to_owned();

        let previous = self.presented.get(id);
        // Sound only on a first alert or an escalation. An update that lowers
        // or holds the level is information, not a new emergency, and a console
        // that sounded on every revision would train a user to silence it.
        let escalated = previous.is_none_or(|held| level > held.level);
        let audible = self.preferences.audio
            && !feed_stale
            && !self.preferences.snoozed
            && self.preferences.volume_percent > 0
            && !self.acknowledged.contains(id)
            && escalated
            && self.gate == Gate::Live;

        let mut actions = Vec::new();
        if previous.is_some_and(|held| held.audible) && !audible {
            actions.push(Action::StopAudio { id: id.clone() });
        }
        let presentation = Presentation {
            id: id.clone(),
            producer: envelope.producer.clone(),
            revision: envelope.revision,
            level,
            headline,
            label: EXPERIMENTAL_LABEL,
            feed_stale,
            audible,
        };
        self.presented.insert(id.clone(), presentation.clone());
        actions.push(Action::Present(presentation));
        if audible {
            actions.push(Action::StartAudio {
                id: id.clone(),
                volume_percent: self.preferences.volume_percent,
            });
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, EXPERIMENTAL_LABEL, Gate, Level, Preferences, Router};
    use eew_protocol::{
        BuildIdentity, Lifecycle, OpaqueId, PRODUCT_ENVELOPE_SCHEMA, ProducerIdentity,
        ProductEnvelope, ProductKind, ProtocolTimestamp, Revision, Sha256Hex,
    };

    fn id(value: &str) -> OpaqueId {
        OpaqueId::new("test", value).expect("valid identifier")
    }

    fn decision(
        product_id: &str,
        revision: u64,
        lifecycle: Lifecycle,
        level: &str,
    ) -> ProductEnvelope {
        let now = ProtocolTimestamp::parse("2026-08-20T00:00:00Z").expect("valid");
        ProductEnvelope {
            schema_version: PRODUCT_ENVELOPE_SCHEMA.to_owned(),
            product_id: id(product_id),
            product_kind: ProductKind::ExperimentalDecision,
            payload_schema_version: "eew.product.experimental-decision/1".to_owned(),
            revision: Revision::new(revision).expect("positive"),
            lifecycle,
            created_utc: now,
            effective_utc: now,
            expiry_utc: None,
            producer: ProducerIdentity {
                component: "detector".to_owned(),
                build: BuildIdentity {
                    build_id: id("build.test"),
                    commit_sha: "0".repeat(40),
                    version: "0".to_owned(),
                    target: "test".to_owned(),
                    dirty: false,
                },
                configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).expect("valid"),
            },
            lineage: Vec::new(),
            status_reason: None,
            canonical_content: None,
            payload: serde_json::json!({ "level": level, "headline": "A test decision." }),
        }
    }

    /// A router whose gate is open, so the audio paths are reachable in tests.
    ///
    /// The shipped gate is closed and no configuration opens it; this exists so
    /// the bounded-audio rules are covered rather than dead.
    fn live_router(preferences: Preferences) -> Router {
        let mut router = Router::new(preferences);
        router.gate = Gate::Live;
        router
    }

    fn present(actions: &[Action]) -> Vec<&super::Presentation> {
        actions
            .iter()
            .filter_map(|action| match action {
                Action::Present(presentation) => Some(presentation),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_shipped_gate_is_closed_and_nothing_sounds_through_it() {
        // L1 and C3 have not passed. The router still runs and still presents,
        // so the seam is exercised, but nothing reaches a speaker.
        assert_eq!(Gate::current(), Gate::Inert);
        let mut router = Router::new(Preferences {
            audio: true,
            volume_percent: 100,
            ..Preferences::default()
        });
        let actions = router.observe(
            &[decision("decision.1", 1, Lifecycle::Active, "warning")],
            Some("service.1"),
            false,
        );
        assert_eq!(present(&actions).len(), 1);
        assert!(!present(&actions)[0].audible);
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, Action::StartAudio { .. }))
        );

        let shown = std::slice::from_ref(present(&actions)[0]);
        let tree = crate::a11y::tree_of(|ui| {
            crate::panels::alerts(ui, &router, shown);
        });
        assert!(
            tree.nodes.iter().all(|(_, node)| !matches!(
                node.role(),
                accesskit::Role::CheckBox | accesskit::Role::Slider
            )),
            "the shipped panel offers output controls without a delivery consumer"
        );
        assert!(tree.nodes.iter().any(|(_, node)| {
            node.label().into_iter().chain(node.value()).any(|text| {
                text.contains("In-window sound is available in Tools → Alert display and sound. Desktop notifications and speech are unavailable")
            })
        }));
        assert!(tree.nodes.iter().any(|(_, node)| {
            node.role() == accesskit::Role::Button && node.label() == Some("Acknowledge")
        }));
    }

    #[test]
    fn issuing_updating_downgrading_and_cancelling_are_each_one_event() {
        let mut router = live_router(Preferences::default());

        // Issue.
        let issued = router.observe(
            &[decision("decision.1", 1, Lifecycle::Active, "watch")],
            Some("service.1"),
            false,
        );
        assert_eq!(present(&issued).len(), 1);
        assert_eq!(present(&issued)[0].level, Level::Watch);

        // Update, upward.
        let updated = router.observe(
            &[decision("decision.1", 2, Lifecycle::Active, "warning")],
            Some("service.1"),
            false,
        );
        assert_eq!(present(&updated).len(), 1);
        assert_eq!(present(&updated)[0].level, Level::Warning);
        assert_eq!(present(&updated)[0].revision, Revision::new(2).expect("ok"));

        // Downgrade. Still one presentation of one identity, replacing.
        let downgraded = router.observe(
            &[decision("decision.1", 3, Lifecycle::Active, "advisory")],
            Some("service.1"),
            false,
        );
        assert_eq!(present(&downgraded).len(), 1);
        assert_eq!(present(&downgraded)[0].level, Level::Advisory);

        // Cancel, with the producer's reason.
        let mut cancelled = decision("decision.1", 4, Lifecycle::Cancelled, "advisory");
        cancelled.status_reason = Some("the detection did not persist".to_owned());
        let actions = router.observe(&[cancelled], Some("service.1"), false);
        assert_eq!(
            actions,
            vec![Action::Withdraw {
                id: id("decision.1"),
                producer: "detector".into(),
                reason: "the detection did not persist".to_owned(),
            }]
        );
        assert!(router.presented_ids().is_empty());
    }

    #[test]
    fn an_expiry_withdraws_and_says_so_even_without_a_reason() {
        let mut router = live_router(Preferences::default());
        router.observe(
            &[decision("decision.1", 1, Lifecycle::Active, "watch")],
            Some("service.1"),
            false,
        );
        let actions = router.observe(
            &[decision("decision.1", 2, Lifecycle::Expired, "watch")],
            Some("service.1"),
            false,
        );
        assert_eq!(
            actions,
            vec![Action::Withdraw {
                id: id("decision.1"),
                producer: "detector".into(),
                reason: "expired without a stated reason".to_owned(),
            }]
        );
    }

    #[test]
    fn a_duplicate_delivery_does_not_present_twice() {
        let mut router = live_router(Preferences::default());
        let envelope = decision("decision.1", 1, Lifecycle::Active, "warning");
        assert_eq!(
            present(&router.observe(std::slice::from_ref(&envelope), Some("service.1"), false))
                .len(),
            1
        );
        // The same revision again, as a transport that duplicated a frame or a
        // resnapshot would deliver it.
        assert!(
            router
                .observe(&[envelope], Some("service.1"), false)
                .is_empty()
        );
    }

    #[test]
    fn a_reordered_delivery_does_not_reinstate_an_older_revision() {
        let mut router = live_router(Preferences::default());
        router.observe(
            &[decision("decision.1", 3, Lifecycle::Active, "warning")],
            Some("service.1"),
            false,
        );
        // Revision 2 arriving after 3. Showing it would move the user's view
        // backwards to a state the producer has already replaced.
        assert!(
            router
                .observe(
                    &[decision("decision.1", 2, Lifecycle::Active, "advisory")],
                    Some("service.1"),
                    false
                )
                .is_empty()
        );
    }

    #[test]
    fn a_stale_feed_marks_the_alert_rather_than_withdrawing_it() {
        let mut router = live_router(Preferences::default());
        router.observe(
            &[decision("decision.1", 1, Lifecycle::Active, "warning")],
            Some("service.1"),
            false,
        );
        let actions = router.observe(
            &[decision("decision.1", 2, Lifecycle::Active, "warning")],
            Some("service.1"),
            true,
        );
        // The decision stands until its producer says otherwise. What changes
        // is that the reader is told the view behind it is not current.
        assert!(present(&actions)[0].feed_stale);
        assert_eq!(router.presented_ids().len(), 1);
    }

    #[test]
    fn freshness_changes_preserve_the_held_revision_and_acknowledgement() {
        let mut router = live_router(Preferences::default());
        let envelope = decision("decision.1", 2, Lifecycle::Active, "warning");
        let snapshot = std::slice::from_ref(&envelope);
        let issued = router.observe(snapshot, Some("service.1"), false);
        let original = present(&issued)[0];
        router.acknowledge(&envelope.product_id);

        let mut duplicate = envelope.clone();
        duplicate.payload = serde_json::json!({"level": "advisory", "headline": "Duplicate."});
        let marked = router.observe(&[duplicate], Some("service.1"), true);
        let mut stale = original.clone();
        stale.feed_stale = true;
        assert_eq!(marked, vec![Action::Present(stale)]);
        let shown = present(&marked)[0];
        let tree = crate::a11y::tree_of(|ui| {
            crate::panels::alerts(ui, &router, std::slice::from_ref(shown));
        });
        assert!(tree.nodes.iter().any(|(_, node)| {
            node.label()
                .into_iter()
                .chain(node.value())
                .any(|text| text.contains("input not current"))
        }));
        assert!(router.observe(snapshot, Some("service.1"), true).is_empty());
        assert!(
            router
                .observe(
                    &[decision("decision.1", 1, Lifecycle::Expired, "warning")],
                    Some("service.1"),
                    false,
                )
                .is_empty()
        );
        assert_eq!(
            router.observe(snapshot, Some("service.1"), false),
            vec![Action::Present(original.clone())]
        );
        assert!(router.is_acknowledged(&envelope.product_id));
    }

    #[test]
    fn going_stale_stops_sound_and_reconnecting_does_not_restart_it() {
        let mut router = live_router(Preferences {
            audio: true,
            ..Preferences::default()
        });
        let watch = decision("decision.1", 1, Lifecycle::Active, "watch");
        let snapshot = std::slice::from_ref(&watch);
        assert!(present(&router.observe(snapshot, Some("service.1"), false))[0].audible);
        let stale = router.observe(snapshot, Some("service.1"), true);
        assert_eq!(
            stale.first(),
            Some(&Action::StopAudio {
                id: watch.product_id.clone()
            })
        );
        assert!(!present(&stale)[0].audible);

        let warning = decision("decision.1", 2, Lifecycle::Active, "warning");
        let snapshot = std::slice::from_ref(&warning);
        for feed_stale in [true, false] {
            let actions = router.observe(snapshot, Some("service.1"), feed_stale);
            assert!(matches!(actions.as_slice(), [Action::Present(p)] if !p.audible));
        }
    }

    #[test]
    fn a_backend_restart_withdraws_what_the_previous_process_was_showing() {
        let mut router = live_router(Preferences::default());
        router.observe(
            &[decision("decision.1", 1, Lifecycle::Active, "warning")],
            Some("service.1"),
            false,
        );
        let actions = router.observe(&[], Some("service.2"), false);
        assert_eq!(
            actions,
            vec![Action::Withdraw {
                id: id("decision.1"),
                producer: "detector".into(),
                reason: "the backend restarted".to_owned(),
            }]
        );
        assert!(router.presented_ids().is_empty());
    }

    #[test]
    fn a_decision_the_backend_stops_holding_is_not_reported_as_cancelled() {
        // Nobody said why, so nothing is attributed to anyone.
        let mut router = live_router(Preferences::default());
        router.observe(
            &[decision("decision.1", 1, Lifecycle::Active, "warning")],
            Some("service.1"),
            false,
        );
        let actions = router.observe(&[], Some("service.1"), false);
        assert_eq!(
            actions,
            vec![Action::Withdraw {
                id: id("decision.1"),
                producer: "detector".into(),
                reason: "the backend no longer holds this decision".to_owned(),
            }]
        );
    }

    #[test]
    fn audio_starts_on_escalation_and_not_on_every_revision() {
        let mut router = live_router(Preferences {
            audio: true,
            volume_percent: 80,
            ..Preferences::default()
        });
        let issued = router.observe(
            &[decision("decision.1", 1, Lifecycle::Active, "watch")],
            Some("service.1"),
            false,
        );
        assert!(issued.contains(&Action::StartAudio {
            id: id("decision.1"),
            volume_percent: 80,
        }));

        // Same level, new revision: information, not a new emergency.
        let repeated = router.observe(
            &[decision("decision.1", 2, Lifecycle::Active, "watch")],
            Some("service.1"),
            false,
        );
        assert!(
            !repeated
                .iter()
                .any(|action| matches!(action, Action::StartAudio { .. }))
        );
        assert!(repeated.contains(&Action::StopAudio {
            id: id("decision.1")
        }));

        // Escalation sounds again.
        let escalated = router.observe(
            &[decision("decision.1", 3, Lifecycle::Active, "warning")],
            Some("service.1"),
            false,
        );
        assert!(escalated.contains(&Action::StartAudio {
            id: id("decision.1"),
            volume_percent: 80,
        }));
    }

    #[test]
    fn every_presentation_is_visible_whether_or_not_it_is_audible() {
        // The non-audio equivalent is not a fallback that a preference can turn
        // off. Audio is the addition; the visible presentation is the alert.
        for preferences in [
            Preferences::default(),
            Preferences {
                audio: true,
                volume_percent: 100,
                ..Preferences::default()
            },
            Preferences {
                audio: true,
                volume_percent: 0,
                ..Preferences::default()
            },
            Preferences {
                audio: true,
                snoozed: true,
                ..Preferences::default()
            },
        ] {
            let mut router = live_router(preferences);
            let actions = router.observe(
                &[decision("decision.1", 1, Lifecycle::Active, "warning")],
                Some("service.1"),
                false,
            );
            let shown = present(&actions);
            assert_eq!(shown.len(), 1, "{preferences:?} produced no presentation");
            assert_eq!(shown[0].label, EXPERIMENTAL_LABEL);
        }
    }

    #[test]
    fn silencing_a_preference_stops_what_is_already_sounding() {
        let mut router = live_router(Preferences {
            audio: true,
            volume_percent: 50,
            ..Preferences::default()
        });
        router.observe(
            &[decision("decision.1", 1, Lifecycle::Active, "warning")],
            Some("service.1"),
            false,
        );
        let actions = router.set_preferences(Preferences {
            audio: false,
            ..Preferences::default()
        });
        assert_eq!(
            actions,
            vec![Action::StopAudio {
                id: id("decision.1")
            }]
        );
    }

    #[test]
    fn acknowledgement_silences_without_cancelling() {
        let mut router = live_router(Preferences {
            audio: true,
            volume_percent: 50,
            ..Preferences::default()
        });
        router.observe(
            &[decision("decision.1", 1, Lifecycle::Active, "warning")],
            Some("service.1"),
            false,
        );
        let actions = router.acknowledge(&id("decision.1"));
        assert_eq!(
            actions,
            vec![Action::StopAudio {
                id: id("decision.1")
            }]
        );
        // The user has seen it. That has not made it stop being true.
        assert_eq!(router.presented_ids().len(), 1);
        assert!(router.is_acknowledged(&id("decision.1")));
    }

    #[test]
    fn an_unreadable_level_is_not_presented_at_all() {
        let mut router = live_router(Preferences::default());
        let mut envelope = decision("decision.1", 1, Lifecycle::Active, "warning");
        envelope.payload = serde_json::json!({ "level": "catastrophic" });
        // Refused rather than mapped onto a neighbour: guessing downwards
        // silences a real alert, guessing upwards raises one nobody issued.
        assert!(
            router
                .observe(&[envelope], Some("service.1"), false)
                .is_empty()
        );
        assert!(router.presented_ids().is_empty());
    }

    #[test]
    fn a_product_that_is_not_a_decision_is_ignored() {
        let mut router = live_router(Preferences::default());
        let mut envelope = decision("station.1", 1, Lifecycle::Active, "warning");
        envelope.product_kind = ProductKind::StationGroundMotion;
        assert!(
            router
                .observe(&[envelope], Some("service.1"), false)
                .is_empty()
        );
    }

    #[test]
    fn many_revisions_replace_one_notification_rather_than_stacking() {
        let mut router = live_router(Preferences::default());
        let mut presented: Vec<super::Presentation> = Vec::new();
        for revision in 1..=6 {
            let level = if revision % 2 == 0 {
                "warning"
            } else {
                "watch"
            };
            for action in router.observe(
                &[decision("decision.1", revision, Lifecycle::Active, level)],
                Some("service.1"),
                false,
            ) {
                if let Action::Present(presentation) = action {
                    // The console replaces by identity. Six notifications for
                    // one decision would be a user scrolling to find which is
                    // current.
                    presented.retain(|held| held.id != presentation.id);
                    presented.push(presentation);
                }
            }
        }
        assert_eq!(presented.len(), 1);
        assert_eq!(presented[0].revision, Revision::new(6).expect("ok"));
        // The label survives every transition, not just the first.
        assert_eq!(presented[0].label, EXPERIMENTAL_LABEL);
        assert_eq!(router.presented_ids().len(), 1);
    }

    #[test]
    fn a_console_restart_presents_once_and_carries_no_acknowledgement() {
        let state = [decision("decision.1", 4, Lifecycle::Active, "warning")];
        let mut before = live_router(Preferences::default());
        before.observe(&state, Some("service.1"), false);
        before.acknowledge(&id("decision.1"));
        assert!(before.is_acknowledged(&id("decision.1")));

        // A new process, given the same coherent state. It presents the alert
        // once, because the alert is still true -- and does not inherit an
        // acknowledgement, because nobody has acknowledged it in this window.
        let mut after = live_router(Preferences::default());
        let actions = after.observe(&state, Some("service.1"), false);
        assert_eq!(present(&actions).len(), 1);
        assert!(!after.is_acknowledged(&id("decision.1")));
    }

    #[test]
    fn acknowledgements_do_not_outlive_the_alerts_they_acknowledge() {
        let mut router = live_router(Preferences::default());
        router.observe(
            &[decision("decision.1", 1, Lifecycle::Active, "warning")],
            Some("service.1"),
            false,
        );
        router.acknowledge(&id("decision.1"));
        assert!(router.is_acknowledged(&id("decision.1")));

        // Withdrawn. The acknowledgement is meaningless now: there is nothing
        // left to have seen, and campaign section 11 permits no backlog that
        // grows for as long as the console runs.
        router.observe(
            &[decision("decision.1", 2, Lifecycle::Cancelled, "warning")],
            Some("service.1"),
            false,
        );
        assert!(!router.is_acknowledged(&id("decision.1")));
        assert_eq!(router.acknowledged_len(), 0);
    }

    #[test]
    fn a_reissued_decision_is_a_new_event_a_user_has_not_acknowledged() {
        let mut router = live_router(Preferences {
            audio: true,
            volume_percent: 70,
            ..Preferences::default()
        });
        router.observe(
            &[decision("decision.1", 1, Lifecycle::Active, "warning")],
            Some("service.1"),
            false,
        );
        router.acknowledge(&id("decision.1"));
        router.observe(
            &[decision("decision.1", 2, Lifecycle::Cancelled, "warning")],
            Some("service.1"),
            false,
        );

        // The same identity, issued again. It sounds, because a user who
        // acknowledged the previous one has not acknowledged this one.
        let actions = router.observe(
            &[decision("decision.1", 3, Lifecycle::Active, "warning")],
            Some("service.1"),
            false,
        );
        assert!(actions.contains(&Action::StartAudio {
            id: id("decision.1"),
            volume_percent: 70,
        }));
    }

    #[test]
    fn the_acknowledgement_set_stays_bounded_by_what_is_presented() {
        let mut router = live_router(Preferences::default());
        for index in 0..500_u64 {
            let name = format!("decision.{index}");
            router.observe(
                &[decision(&name, 1, Lifecycle::Active, "warning")],
                Some("service.1"),
                false,
            );
            router.acknowledge(&id(&name));
            // Each one withdrawn before the next arrives, as a stream of short
            // decisions would be.
            router.observe(
                &[decision(&name, 2, Lifecycle::Expired, "warning")],
                Some("service.1"),
                false,
            );
        }
        assert_eq!(router.acknowledged_len(), 0);
        assert!(router.presented_ids().is_empty());
    }
}
