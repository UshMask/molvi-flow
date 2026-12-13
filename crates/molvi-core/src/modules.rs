//! Built-in capability contracts. Registration is independent from the application coordinator.
use crate::pipeline::BoxFuture;
use anyhow::{anyhow, bail, Result};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleState {
    Disabled,
    Enabled,
    Unavailable(String),
    Error(String),
}

pub struct ModuleDescriptor {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub category: &'static str,
    pub dependencies: &'static [&'static str],
}

pub trait TextModule: Send + Sync {
    fn descriptor(&self) -> ModuleDescriptor;
    fn available(&self) -> Result<()> {
        Ok(())
    }
    /// Allocate clients/resources only when enabled. Partial startup must be cleaned by stop.
    fn start(&mut self) -> Result<()>;
    fn stop(&mut self);
    fn transform<'a>(&'a self, input: &'a str) -> BoxFuture<'a, Result<String>>;
}

struct Registered {
    module: Box<dyn TextModule>,
    state: ModuleState,
}
#[derive(Default)]
pub struct ModuleRegistry {
    entries: BTreeMap<&'static str, Registered>,
    order: Vec<&'static str>,
}

impl ModuleRegistry {
    pub fn register(&mut self, module: impl TextModule + 'static) -> Result<()> {
        let id = module.descriptor().id;
        if self.entries.contains_key(id) {
            bail!("Duplicate module: {id}");
        }
        self.entries.insert(
            id,
            Registered {
                module: Box::new(module),
                state: ModuleState::Disabled,
            },
        );
        Ok(())
    }
    pub fn state(&self, id: &str) -> Option<&ModuleState> {
        self.entries.get(id).map(|m| &m.state)
    }
    fn resolve(
        &self,
        id: &'static str,
        visiting: &mut BTreeSet<&'static str>,
        order: &mut Vec<&'static str>,
    ) -> Result<()> {
        if order.contains(&id) {
            return Ok(());
        }
        if !visiting.insert(id) {
            bail!("Module dependency cycle: {id}");
        }
        let entry = self
            .entries
            .get(id)
            .ok_or_else(|| anyhow!("Unknown module: {id}"))?;
        for dependency in entry.module.descriptor().dependencies {
            self.resolve(dependency, visiting, order)?;
        }
        visiting.remove(id);
        order.push(id);
        Ok(())
    }
    pub fn enable(&mut self, ids: &[&'static str]) -> Result<()> {
        let mut order = Vec::new();
        for id in ids {
            self.resolve(id, &mut BTreeSet::new(), &mut order)?;
        }
        // Validate all dependencies before allocating any resources.
        for id in &order {
            let entry = self.entries.get_mut(id).unwrap();
            if let Err(error) = entry.module.available() {
                self.stop_affected(id);
                self.entries.get_mut(id).unwrap().state =
                    ModuleState::Unavailable(error.to_string());
                return Err(error);
            }
        }
        let mut started: Vec<&'static str> = Vec::new();
        for id in order {
            let entry = self.entries.get_mut(id).unwrap();
            if entry.state == ModuleState::Enabled {
                continue;
            }
            if let Err(error) = entry.module.start() {
                entry.module.stop();
                entry.state = ModuleState::Error(error.to_string());
                for previous in started.iter().rev() {
                    self.stop_one(previous);
                }
                return Err(error);
            }
            entry.state = ModuleState::Enabled;
            started.push(id);
            self.order.push(id);
        }
        Ok(())
    }
    fn stop_one(&mut self, id: &str) {
        if let Some(entry) = self.entries.get_mut(id) {
            if entry.state == ModuleState::Enabled {
                entry.module.stop();
            }
            entry.state = ModuleState::Disabled;
        }
        self.order.retain(|value| *value != id);
    }
    /// A failed dependency invalidates its live dependents as well. Stop in reverse
    /// activation order so nobody retains a resource owned by the failed module.
    fn stop_affected(&mut self, id: &str) {
        let mut affected = BTreeSet::from([id.to_owned()]);
        loop {
            let before = affected.len();
            for (candidate, entry) in &self.entries {
                if entry
                    .module
                    .descriptor()
                    .dependencies
                    .iter()
                    .any(|dep| affected.contains(*dep))
                {
                    affected.insert((*candidate).to_owned());
                }
            }
            if affected.len() == before {
                break;
            }
        }
        let stop: Vec<_> = self
            .order
            .iter()
            .rev()
            .copied()
            .filter(|id| affected.contains(*id))
            .collect();
        for id in stop {
            self.stop_one(id);
        }
    }
    pub fn disable(&mut self, id: &str) -> Result<()> {
        for entry in self.entries.values() {
            if entry.state == ModuleState::Enabled
                && entry.module.descriptor().dependencies.contains(&id)
            {
                bail!(
                    "Module {id} is required by {}",
                    entry.module.descriptor().id
                );
            }
        }
        if !self.entries.contains_key(id) {
            bail!("Unknown module: {id}");
        }
        self.stop_one(id);
        Ok(())
    }
    pub async fn transform(&mut self, id: &str, text: &str) -> Result<String> {
        let entry = self
            .entries
            .get_mut(id)
            .ok_or_else(|| anyhow!("Unknown module: {id}"))?;
        if entry.state != ModuleState::Enabled {
            bail!("Module {id} is not enabled");
        }
        let result = entry.module.transform(text).await;
        if let Err(error) = &result {
            self.stop_affected(id);
            self.entries.get_mut(id).unwrap().state = ModuleState::Error(error.to_string());
        }
        result
    }
}
impl Drop for ModuleRegistry {
    fn drop(&mut self) {
        while let Some(id) = self.order.pop() {
            if let Some(entry) = self.entries.get_mut(id) {
                entry.module.stop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicI32, Ordering},
        Arc,
    };
    struct TestModule {
        id: &'static str,
        dependencies: &'static [&'static str],
        live: Arc<AtomicI32>,
        started: bool,
        fail: bool,
        fail_transform: bool,
    }
    impl TextModule for TestModule {
        fn descriptor(&self) -> ModuleDescriptor {
            ModuleDescriptor {
                id: self.id,
                name: self.id,
                description: "test",
                category: "test",
                dependencies: self.dependencies,
            }
        }
        fn start(&mut self) -> Result<()> {
            self.started = true;
            self.live.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                bail!("failure");
            }
            Ok(())
        }
        fn stop(&mut self) {
            if self.started {
                self.live.fetch_sub(1, Ordering::SeqCst);
                self.started = false;
            }
        }
        fn transform<'a>(&'a self, input: &'a str) -> BoxFuture<'a, Result<String>> {
            Box::pin(async move {
                if self.fail_transform {
                    bail!("transform failure");
                }
                Ok(input.into())
            })
        }
    }
    fn module(
        id: &'static str,
        dependencies: &'static [&'static str],
        live: &Arc<AtomicI32>,
        fail: bool,
    ) -> TestModule {
        TestModule {
            id,
            dependencies,
            live: live.clone(),
            started: false,
            fail,
            fail_transform: false,
        }
    }
    #[tokio::test]
    async fn failed_dependency_stops_dependents_but_keeps_independent_module() {
        let live = Arc::new(AtomicI32::new(0));
        let mut registry = ModuleRegistry::default();
        let mut source = module("a", &[], &live, false);
        source.fail_transform = true;
        registry.register(source).unwrap();
        registry
            .register(module("b", &["a"], &live, false))
            .unwrap();
        registry
            .register(module("c", &["b"], &live, false))
            .unwrap();
        registry
            .register(module("independent", &[], &live, false))
            .unwrap();
        registry.enable(&["c", "independent"]).unwrap();
        assert!(registry.transform("a", "text").await.is_err());
        assert_eq!(live.load(Ordering::SeqCst), 1);
        assert_eq!(registry.state("c"), Some(&ModuleState::Disabled));
        assert!(registry.transform("c", "text").await.is_err());
        assert_eq!(
            registry.transform("independent", "text").await.unwrap(),
            "text"
        );
        drop(registry);
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn dependencies_and_disable_really_release_resources() {
        let live = Arc::new(AtomicI32::new(0));
        let mut registry = ModuleRegistry::default();
        registry.register(module("a", &[], &live, false)).unwrap();
        registry
            .register(module("b", &["a"], &live, false))
            .unwrap();
        assert!(registry.transform("b", "text").await.is_err());
        registry.enable(&["b"]).unwrap();
        assert_eq!(live.load(Ordering::SeqCst), 2);
        assert!(registry.disable("a").is_err());
        registry.disable("b").unwrap();
        registry.disable("a").unwrap();
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }
    #[test]
    fn partial_start_rolls_back_and_cycles_do_not_allocate() {
        let live = Arc::new(AtomicI32::new(0));
        let mut r = ModuleRegistry::default();
        r.register(module("a", &[], &live, false)).unwrap();
        r.register(module("b", &["a"], &live, true)).unwrap();
        assert!(r.enable(&["b"]).is_err());
        assert_eq!(live.load(Ordering::SeqCst), 0);
        let mut r = ModuleRegistry::default();
        r.register(module("a", &["b"], &live, false)).unwrap();
        r.register(module("b", &["a"], &live, false)).unwrap();
        assert!(r.enable(&["a"]).is_err());
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }
}
