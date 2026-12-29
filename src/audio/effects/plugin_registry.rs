use std::{collections::BTreeMap, path::PathBuf, sync::RwLock};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Clap,
    Vst3,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Self::Clap => "CLAP",
            Self::Vst3 => "VST3",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub category: String,
    pub format: Format,
    pub path: PathBuf,
    #[serde(default)]
    pub parameters: Vec<PluginParameter>,
    #[serde(default)]
    pub state: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginParameter {
    pub id: u32,
    pub name: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub value: f64,
    pub stepped: bool,
}

impl Plugin {
    pub(super) fn validate(&self) -> Result<(), &'static str> {
        if self.id.is_empty() || self.state.len() > 512_000 || self.parameters.len() > 2048 {
            return Err("Invalid external plugin configuration");
        }
        let mut ids = std::collections::BTreeSet::new();
        for p in &self.parameters {
            if !ids.insert(p.id)
                || !p.min.is_finite()
                || !p.max.is_finite()
                || !(p.min..=p.max).contains(&p.default)
                || !(p.min..=p.max).contains(&p.value)
            {
                return Err("Invalid external plugin parameter");
            }
        }
        Ok(())
    }

    pub fn availability(&self) -> Option<String> {
        resolve(self).err()
    }

    pub fn reset(&mut self) {
        self.state.clear();
        for parameter in &mut self.parameters {
            parameter.value = parameter.default;
        }
    }
}

static REGISTRY: RwLock<BTreeMap<(Format, String), Plugin>> = RwLock::new(BTreeMap::new());

pub(super) fn replace(entries: Vec<Plugin>) -> Vec<Plugin> {
    let mut registry = REGISTRY.write().unwrap();
    registry.clear();
    for plugin in entries {
        let key = (plugin.format, plugin.id.clone());
        registry
            .entry(key)
            .and_modify(|previous| {
                if previous.unavailable.is_some() && plugin.unavailable.is_none() {
                    *previous = plugin.clone();
                }
            })
            .or_insert(plugin);
    }
    registry.values().cloned().collect()
}

pub(super) fn resolve(config: &Plugin) -> Result<PathBuf, String> {
    let registry = REGISTRY.read().unwrap();
    let plugin = registry.get(&(config.format, config.id.clone())).ok_or_else(|| {
        format!("{} plugin is missing from the installed catalog. Scan installed plugins to locate it.", config.format.name())
    })?;
    if let Some(reason) = &plugin.unavailable {
        return Err(reason.clone());
    }
    Ok(plugin.path.clone())
}
