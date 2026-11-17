//! Loss and delivery stamps shared by the finite capture callback and station owner.

use std::sync::{
    Mutex, MutexGuard,
    atomic::{AtomicU64, Ordering},
};

use anyhow::Result;

pub(super) struct Route {
    pub connection: String,
    state: Mutex<Continuity>,
}

#[derive(Default)]
pub(super) struct Continuity {
    pub selected: bool,
    pub standby_generation: u64,
    pub primary_transport_loss: Option<u64>,
}

impl Route {
    pub fn new(connection: String) -> Self {
        Self {
            connection,
            state: Mutex::new(Continuity::default()),
        }
    }

    pub fn state(&self) -> Result<MutexGuard<'_, Continuity>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("regional standby continuity state poisoned"))
    }

    pub fn stamp(
        &self,
        connection: &str,
        station_generation: &AtomicU64,
    ) -> Result<(u64, Option<u64>)> {
        let state = self.state()?;
        Ok((
            station_generation.load(Ordering::Acquire),
            (connection == self.connection).then_some(state.standby_generation),
        ))
    }

    pub fn break_continuity(
        &self,
        primary: &str,
        connection: &str,
        transport_loss: bool,
        station_generation: &AtomicU64,
    ) -> Result<()> {
        let mut state = self.state()?;
        if connection == self.connection {
            state.standby_generation = state
                .standby_generation
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("regional standby generation overflow"))?;
        }
        let selected = if state.selected {
            &self.connection
        } else {
            primary
        };
        if connection == selected {
            let generation = station_generation.fetch_add(1, Ordering::AcqRel) + 1;
            state.primary_transport_loss =
                (!state.selected && transport_loss).then_some(generation);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standby_disruption_invalidates_overlap_without_resetting_the_primary() -> Result<()> {
        let route = Route::new("standby".to_owned());
        let generation = AtomicU64::new(0);
        assert_eq!(route.stamp("standby", &generation)?, (0, Some(0)));

        route.break_continuity("primary", "standby", true, &generation)?;
        assert_eq!(route.stamp("standby", &generation)?, (0, Some(1)));
        assert_eq!(route.state()?.primary_transport_loss, None);

        route.break_continuity("primary", "primary", true, &generation)?;
        assert_eq!(route.state()?.primary_transport_loss, Some(1));
        assert_eq!(route.stamp("primary", &generation)?, (1, None));
        route.break_continuity("primary", "primary", false, &generation)?;
        assert_eq!(route.state()?.primary_transport_loss, None);

        route.state()?.selected = true;
        route.break_continuity("primary", "primary", true, &generation)?;
        assert_eq!(route.stamp("standby", &generation)?, (2, Some(1)));
        route.break_continuity("primary", "standby", false, &generation)?;
        assert_eq!(route.stamp("standby", &generation)?, (3, Some(2)));
        assert_eq!(route.state()?.primary_transport_loss, None);
        Ok(())
    }
}
