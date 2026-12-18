//! Process-wide send-path diagnostics registry and control API.

use super::*;

#[derive(Default)]
pub(super) struct Registry {
    pub(super) phase: usize,
    /// Set exactly once, by `close`; the registry is closed when it is set.
    pub(super) finalized_ns: Option<u64>,
    pub(super) components: Vec<Arc<Component>>,
    pub(super) errors: u64,
}
impl Registry {
    pub(super) fn closed(&self) -> bool {
        self.finalized_ns.is_some()
    }

    pub(super) fn close(&mut self) -> Result<(), &'static str> {
        if self.closed() {
            return Ok(());
        }
        if self.phase != 4 {
            return Err("native send diagnostics require idle phase before closing");
        }
        let cuts: Vec<_> = self
            .components
            .iter()
            .map(|component| component.try_exclusive())
            .collect::<Result<_, _>>()?;
        if !self
            .components
            .iter()
            .all(|component| component.quiescent())
        {
            return Err("native send diagnostics require quiescent ownership before closing");
        }
        for cut in cuts {
            cut.seal();
        }
        self.finalized_ns = Some(now_ns());
        Ok(())
    }

    pub(super) fn advance(&mut self, next: usize) -> Result<(), &'static str> {
        if self.closed() || (next != self.phase && next != self.phase + 1) {
            return Err("native diagnostic phase is out of order");
        }
        if next == self.phase {
            return Ok(());
        }
        let cuts: Vec<_> = self
            .components
            .iter()
            .map(|component| component.try_exclusive())
            .collect::<Result<_, _>>()?;
        for component in &self.components {
            component.advance_exclusive(next, now_ns())?;
        }
        drop(cuts);
        self.phase = next;
        Ok(())
    }

    pub(super) fn json(&self, enabled: bool) -> Result<String, &'static str> {
        serde_json::to_string(&serde_json::json!({
            "schema": "g6-native-send-path/1", "enabled": enabled,
            "finalized": enabled && self.closed(), "phase": PHASE_NAMES[self.phase],
            "monoNs": self.finalized_ns.unwrap_or_else(now_ns).to_string(),
            "phaseOrder": PHASE_NAMES, "bucketUpperBoundsNs": (0..BUCKET_COUNT-1).map(|i| 1_000_u64 << i).collect::<Vec<_>>(),
            "errors": self.errors, "components": self.components.iter().map(|component| component.snapshot()).collect::<Vec<_>>()
        })).map_err(|_| "native diagnostic snapshot serialization failed")
    }
}
/// The registry is recovered on poison rather than panicking, because
/// `register` runs on server socket setup. `close` sets its terminal state last,
/// after every fallible check, so it is closed or not. `advance` can panic
/// between components and leave them at mixed phases, which is no worse than
/// the state its existing `Err` path leaves; the next out-of-order cut is
/// refused either way.
pub(super) fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}

pub(crate) fn register(kind: &'static str) -> Option<Arc<Component>> {
    if !enabled() {
        return None;
    }
    let mut registry = registry().lock().unwrap_or_else(PoisonError::into_inner);
    if registry.closed() || registry.components.len() >= MAX_COMPONENTS {
        registry.errors += 1;
        return None;
    }
    let component = Arc::new(Component::new_at(kind, registry.phase));
    registry.components.push(Arc::clone(&component));
    Some(component)
}

/// Private diagnostic seam, never an application performance promise. Call
/// `closed` only after endpoint shutdown and bounded quiescence. Reads before
/// that are provisional: old-origin intervals can still finish in later phases.
pub(crate) fn control(phase: Option<&str>) -> Result<String, &'static str> {
    let enabled = enabled();
    let mut registry = registry().lock().unwrap_or_else(PoisonError::into_inner);
    if phase.is_some_and(|name| name != "closed" && !PHASE_NAMES[1..].contains(&name)) {
        return Err("unknown native diagnostic phase");
    }
    if enabled {
        if let Some(name) = phase {
            if name == "closed" {
                registry.close()?;
            } else {
                let next = PHASE_NAMES
                    .iter()
                    .position(|&entry| entry == name)
                    .filter(|&index| index > 0)
                    .ok_or("unknown native diagnostic phase")?;
                registry.advance(next)?;
            }
        }
    }
    registry.json(enabled)
}
