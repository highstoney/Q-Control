//! Profile model and confined JSON storage.
//!
//! Schema 5 stores typed actions in optional twelve-group clusters, with one
//! default cluster, three legacy layers, per-cluster active group and side colour,
//! reserved DPI binding, optional cycle shortcut and requested lighting.
//! Schema 4 profiles migrate into Cluster 1 without creating further clusters.
//! Schema 3 profiles (key chords only) migrate into group 1 with every chord
//! preserved as `Action::Key`; schema 2 (13 flat bindings) and schema 1 (12
//! bindings, no lighting) migrate through the same chain. Nothing is written to
//! the device when a profile is loaded; lighting is applied only by an explicit
//! user action while a control session is active.

use crate::action::Action;
use crate::keymap::KeyChord;
use crate::lighting::{LightingRequest, Rgb};
use crate::{CONTROL_COUNT, DPI_CONTROL};
use serde::{Deserialize, Deserializer, Serialize};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const SCHEMA_VERSION: u32 = 5;
pub const SCHEMA_V4: u32 = 4;
pub const CLUSTER_COUNT: usize = 1; // only the existing default Cluster 1
pub const MAX_CLUSTERS: usize = 12;
pub const LEGACY_SCHEMA_VERSION: u32 = 1;
pub const SCHEMA_V2: u32 = 2;
pub const SCHEMA_V3: u32 = 3;
pub const LEGACY_BINDING_COUNT: usize = 12;
/// Number of groups in a fresh or migrated legacy profile.
pub const GROUP_COUNT: usize = 3;
pub const MAX_GROUPS: usize = 12;
pub const GROUP_BINDING_COUNT: usize = 12;
pub const LAYER_COUNT: usize = 3;
pub const GROUP_NAME_MAX: usize = 24;
const MAX_PROFILE_BYTES: u64 = 1024 * 1024;

/// Default group colours: red, blue, yellow.
pub const DEFAULT_GROUP_COLORS: [Rgb; GROUP_COUNT] = [
    Rgb::new(0xC0, 0x39, 0x2B),
    Rgb::new(0x2F, 0x6F, 0xC4),
    Rgb::new(0xD9, 0xB0, 0x2A),
];

pub const DEFAULT_GROUP_NAMES: [&str; GROUP_COUNT] = ["Group 1", "Group 2", "Group 3"];
pub const DEFAULT_LAYER_NAMES: [&str; LAYER_COUNT] = ["Layer 1", "Layer 2", "Layer 3"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutGroup {
    pub name: String,
    pub color: Rgb,
    pub bindings: [Option<Action>; GROUP_BINDING_COUNT],
    /// Per-side-button lighting overrides (index 0..=11 = B1..B12).
    /// Absent means "use the group's colour"; present means a per-button
    /// override for press feedback.
    #[serde(default)]
    pub button_color_overrides: [Option<Rgb>; GROUP_BINDING_COUNT],
}

impl ShortcutGroup {
    pub fn new(name: impl Into<String>, color: Rgb) -> Self {
        Self {
            name: name.into(),
            color,
            bindings: std::array::from_fn(|_| None),
            button_color_overrides: std::array::from_fn(|_| None),
        }
    }

    pub fn default_at(index: usize) -> Self {
        Self::new(
            format!("Group {}", index + 1),
            DEFAULT_GROUP_COLORS[index % GROUP_COUNT],
        )
    }
}

/// A momentary or toggleable overlay of twelve side bindings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layer {
    pub name: String,
    pub bindings: [Option<Action>; GROUP_BINDING_COUNT],
}

impl Layer {
    pub fn default_at(index: usize) -> Self {
        Self {
            name: DEFAULT_LAYER_NAMES[index.min(LAYER_COUNT - 1)].to_string(),
            bindings: std::array::from_fn(|_| None),
        }
    }
}

/// Stored inactive cluster. The live cluster remains in Profile.groups to
/// preserve existing group APIs; exactly one inactive entry is None.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Cluster {
    pub groups: Vec<ShortcutGroup>,
    pub active_group: u8,
    pub side: Rgb,
}
impl Cluster {
    fn blank() -> Self {
        Self {groups:(0..MAX_GROUPS).map(ShortcutGroup::default_at).collect(),active_group:0,side:DEFAULT_GROUP_COLORS[0]}
    }
}
fn blank_inactive_clusters()->Vec<Option<Cluster>> {
    (0..CLUSTER_COUNT).map(|i|if i==0 {None}else{Some(Cluster::blank())}).collect()
}
fn default_cluster_names()->Vec<String> {(1..=CLUSTER_COUNT).map(|i|format!("Cluster {i}")).collect()}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Profile {
    pub schema: u32,
    pub name: String,
    pub groups: Vec<ShortcutGroup>,
    pub layers: [Layer; LAYER_COUNT],
    pub active_group: u8,
    pub active_cluster: u8,
    pub inactive_clusters: Vec<Option<Cluster>>,
    pub cluster_names: Vec<String>,
    pub dpi_binding: Option<Action>,
    /// Control index that cycles groups on press, or `None`.
    pub cycle_control: Option<usize>,
    pub lighting: LightingRequest,
}

#[derive(Deserialize)]
struct RawProfile {
    schema: u32,
    name: String,
    #[serde(default)]
    bindings: Option<Vec<Option<KeyChord>>>,
    #[serde(default)]
    lighting: Option<LightingRequest>,
    #[serde(default)]
    groups: Option<Vec<RawGroup>>,
    #[serde(default)]
    layers: Option<Vec<RawLayer>>,
    #[serde(default)]
    active_group: Option<u8>,
    #[serde(default)]
    active_cluster: Option<u8>,
    #[serde(default)]
    inactive_clusters: Option<Vec<Option<RawCluster>>>,
    #[serde(default)]
    cluster_names: Option<Vec<String>>,
    #[serde(default)]
    dpi_binding: Option<serde_json::Value>,
    #[serde(default)]
    cycle_control: Option<usize>,
}

#[derive(Deserialize)]
struct RawCluster {
    groups:Vec<RawGroup>,
    active_group:u8,
    side:Rgb,
}

#[derive(Deserialize)]
struct RawGroup {
    name: String,
    color: Rgb,
    bindings: Vec<serde_json::Value>,
    #[serde(default)]
    button_color_overrides: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawLayer {
    name: String,
    bindings: Vec<serde_json::Value>,
}

fn legacy_binding(value: &serde_json::Value) -> Result<Option<Action>, ProfileError> {
    if value.is_null() {
        return Ok(None);
    }
    let chord: KeyChord = serde_json::from_value(value.clone())
        .map_err(|e| ProfileError::Invalid(format!("invalid key binding {value}: {e}")))?;
    Ok(Some(Action::Key(chord)))
}

fn action_binding(value: &serde_json::Value) -> Result<Option<Action>, ProfileError> {
    if value.is_null() {
        return Ok(None);
    }
    let action: Action = serde_json::from_value(value.clone())
        .map_err(|e| ProfileError::Invalid(format!("invalid action binding {value}: {e}")))?;
    Ok(Some(action))
}

fn read_groups(
    raw_groups: Vec<RawGroup>,
    legacy: bool,
) -> Result<Vec<ShortcutGroup>, ProfileError> {
    if (legacy && raw_groups.len() != GROUP_COUNT) || !(1..=MAX_GROUPS).contains(&raw_groups.len()) {
        return Err(ProfileError::Invalid(format!(
            "profile group count must be valid (1..={MAX_GROUPS}, legacy {GROUP_COUNT}), got {}",
            raw_groups.len()
        )));
    }
    let mut groups = Vec::with_capacity(raw_groups.len());
    for (index, raw_group) in raw_groups.into_iter().enumerate() {
        validate_group_name(&raw_group.name)?;
        if raw_group.bindings.len() != GROUP_BINDING_COUNT {
            return Err(ProfileError::Invalid(format!(
                "group {index} must contain {GROUP_BINDING_COUNT} bindings, got {}",
                raw_group.bindings.len()
            )));
        }
        let mut bindings: [Option<Action>; GROUP_BINDING_COUNT] = std::array::from_fn(|_| None);
        for (slot, value) in raw_group.bindings.iter().enumerate() {
            bindings[slot] = if legacy {
                legacy_binding(value)?
            } else {
                action_binding(value)?
            };
        }
        let mut button_color_overrides: [Option<Rgb>; GROUP_BINDING_COUNT] =
            std::array::from_fn(|_| None);
        for (slot, value) in raw_group.button_color_overrides.iter().enumerate() {
            if slot >= GROUP_BINDING_COUNT {
                return Err(ProfileError::Invalid(format!(
                    "group {index} has too many button color overrides"
                )));
            }
            button_color_overrides[slot] = match value {
                serde_json::Value::Null => None,
                other => Some(
                    Rgb::deserialize(other)
                        .map_err(|e| ProfileError::Invalid(format!("invalid button override: {e}")))?,
                ),
            };
        }
        groups.push(ShortcutGroup {
            name: raw_group.name,
            color: raw_group.color,
            bindings,
            button_color_overrides,
        });
    }
    Ok(groups)
}

fn read_layers(raw_layers: Vec<RawLayer>) -> Result<[Layer; LAYER_COUNT], ProfileError> {
    if raw_layers.len() != LAYER_COUNT {
        return Err(ProfileError::Invalid(format!(
            "profile must contain {LAYER_COUNT} layers, got {}",
            raw_layers.len()
        )));
    }
    let mut layers: [Layer; LAYER_COUNT] = std::array::from_fn(Layer::default_at);
    for (index, raw_layer) in raw_layers.into_iter().enumerate() {
        validate_group_name(&raw_layer.name)?;
        if raw_layer.bindings.len() != GROUP_BINDING_COUNT {
            return Err(ProfileError::Invalid(format!(
                "layer {index} must contain {GROUP_BINDING_COUNT} bindings, got {}",
                raw_layer.bindings.len()
            )));
        }
        let mut bindings: [Option<Action>; GROUP_BINDING_COUNT] = std::array::from_fn(|_| None);
        for (slot, value) in raw_layer.bindings.iter().enumerate() {
            bindings[slot] = action_binding(value)?;
        }
        layers[index] = Layer {
            name: raw_layer.name,
            bindings,
        };
    }
    Ok(layers)
}

impl Profile {
    pub fn empty(name: impl Into<String>) -> Self {
        Self {
            schema: SCHEMA_VERSION,
            name: name.into(),
            groups: (0..GROUP_COUNT).map(ShortcutGroup::default_at).collect(),
            layers: std::array::from_fn(Layer::default_at),
            active_group: 0,
            active_cluster:0,
            inactive_clusters:blank_inactive_clusters(),
            cluster_names:default_cluster_names(),
            dpi_binding: None,
            cycle_control: None,
            lighting: LightingRequest::default(),
        }
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.schema != SCHEMA_VERSION {
            return Err(ProfileError::Invalid(format!(
                "unsupported profile schema {} (expected {SCHEMA_VERSION})",
                self.schema
            )));
        }
        validate_profile_name(&self.name)?;
        if !(1..=MAX_GROUPS).contains(&self.groups.len()) { return Err(ProfileError::Invalid(format!("profile must have 1..={MAX_GROUPS} groups"))); }
        for group in &self.groups {
            validate_group_name(&group.name)?;
        }
        for layer in &self.layers {
            validate_group_name(&layer.name)?;
        }
        if self.active_group as usize >= self.groups.len() {
            return Err(ProfileError::Invalid(format!(
                "active group {} exceeds group count {}",
                self.active_group, self.groups.len()
            )));
        }
        if !(CLUSTER_COUNT..=MAX_CLUSTERS).contains(&self.inactive_clusters.len()) || self.cluster_names.len()!=self.inactive_clusters.len() || self.active_cluster as usize>=self.inactive_clusters.len() {return Err(ProfileError::Invalid("invalid cluster list or active cluster".into()));}
        for name in &self.cluster_names {validate_group_name(name)?;}
        for (i,stored) in self.inactive_clusters.iter().enumerate() {
            if i==self.active_cluster as usize {
                if stored.is_some(){return Err(ProfileError::Invalid("active cluster must not be duplicated".into()));}
            } else {
                let c=stored.as_ref().ok_or_else(||ProfileError::Invalid("missing inactive cluster".into()))?;
                if c.groups.len()!=MAX_GROUPS || c.active_group as usize>=c.groups.len(){return Err(ProfileError::Invalid("invalid inactive cluster groups".into()));}
                for g in &c.groups {validate_group_name(&g.name)?;}
            }
        }
        if let Some(control) = self.cycle_control {
            if control >= CONTROL_COUNT {
                return Err(ProfileError::Invalid(format!(
                    "cycle control {control} is outside 0..{CONTROL_COUNT}"
                )));
            }
        }
        Ok(())
    }

    pub fn ensure_cluster_one(&mut self) { while self.groups.len()<MAX_GROUPS { self.groups.push(ShortcutGroup::default_at(self.groups.len())); } }

    pub fn active_cluster(&self)->usize {self.active_cluster as usize}
    pub fn cluster_count(&self)->usize {self.cluster_names.len()}
    pub fn cluster_name(&self,index:usize)->&str {self.cluster_names.get(index).map(String::as_str).unwrap_or("Cluster")}
    pub fn add_cluster(&mut self)->Result<usize,ProfileError> {
        if self.cluster_count()>=MAX_CLUSTERS{return Err(ProfileError::Invalid(format!("maximum {MAX_CLUSTERS} clusters")));}
        let index=self.cluster_count();self.cluster_names.push(format!("Cluster {}",index+1));self.inactive_clusters.push(Some(Cluster::blank()));Ok(index)
    }
    pub fn rename_cluster(&mut self,index:usize,name:&str)->Result<(),ProfileError>{
        let name=name.trim();validate_group_name(name)?;let target=self.cluster_names.get_mut(index).ok_or_else(||ProfileError::Invalid("cluster does not exist".into()))?;*target=name.to_string();Ok(())
    }
    pub fn switch_cluster(&mut self,index:usize)->bool {
        if index>=self.inactive_clusters.len() || index==self.active_cluster(){return false;}
        self.ensure_cluster_one();
        let Some(next)=self.inactive_clusters[index].take() else {return false;};
        let previous=self.active_cluster();
        self.inactive_clusters[previous]=Some(Cluster{
            groups:std::mem::replace(&mut self.groups,next.groups),
            active_group:self.active_group,side:self.lighting.side,
        });
        self.active_cluster=index as u8;self.active_group=next.active_group;
        self.lighting.side=next.side;
        true
    }

    pub fn add_group(&mut self) -> Result<usize, ProfileError> {
        if self.groups.len() >= MAX_GROUPS { return Err(ProfileError::Invalid(format!("maximum {MAX_GROUPS} groups per profile"))); }
        let index = self.groups.len();
        self.groups.push(ShortcutGroup::default_at(index));
        Ok(index)
    }
    pub fn rename_group(&mut self, index: usize, name: &str) -> Result<(), ProfileError> {
        let name = name.trim(); validate_group_name(name)?;
        let group = self.groups.get_mut(index).ok_or_else(||ProfileError::Invalid("group does not exist".into()))?;
        group.name = name.to_string(); Ok(())
    }

    pub fn active_group(&self) -> usize {
        (self.active_group as usize).min(self.groups.len().saturating_sub(1))
    }

    pub fn group(&self, index: usize) -> &ShortcutGroup {
        &self.groups[index.min(self.groups.len().saturating_sub(1))]
    }

    pub fn group_mut(&mut self, index: usize) -> &mut ShortcutGroup {
        let index = index.min(self.groups.len().saturating_sub(1));
        &mut self.groups[index]
    }

    pub fn layer(&self, index: usize) -> &Layer {
        &self.layers[index.min(LAYER_COUNT - 1)]
    }

    pub fn layer_mut(&mut self, index: usize) -> &mut Layer {
        let index = index.min(LAYER_COUNT - 1);
        &mut self.layers[index]
    }

    pub fn group_binding(&self, control: usize) -> Option<Action> {
        self.group(self.active_group())
            .bindings
            .get(control)
            .and_then(|b| b.clone())
    }

    pub fn layer_binding(&self, layer: usize, control: usize) -> Option<Action> {
        self.layer(layer)
            .bindings
            .get(control)
            .and_then(|b| b.clone())
    }

    /// Binding for one of the thirteen controls (active group, or DPI).
    pub fn binding(&self, control: usize) -> Option<Action> {
        if control == DPI_CONTROL {
            self.dpi_binding.clone()
        } else {
            self.group_binding(control)
        }
    }

    pub fn set_binding(&mut self, control: usize, action: Option<Action>) {
        if control == DPI_CONTROL {
            self.dpi_binding = action;
        } else if control < GROUP_BINDING_COUNT {
            let active = self.active_group();
            self.group_mut(active).bindings[control] = action;
        }
    }

    pub fn set_layer_binding(&mut self, layer: usize, control: usize, action: Option<Action>) {
        if control < GROUP_BINDING_COUNT {
            self.layer_mut(layer).bindings[control] = action;
        }
    }

    pub fn set_active_group(&mut self, index: usize) -> bool {
        if index >= self.groups.len() || index == self.active_group() {
            return false;
        }
        self.active_group = index as u8;
        true
    }

    pub fn cycle_group(&mut self) -> usize {
        let next = (self.active_group() + 1) % self.groups.len();
        self.active_group = next as u8;
        next
    }

    fn from_raw(raw: RawProfile) -> Result<Self, ProfileError> {
        validate_profile_name(&raw.name)?;
        let lighting = raw.lighting.unwrap_or_default();
        let (groups, layers, active_group, dpi_binding, cycle_control) = match raw.schema {
            LEGACY_SCHEMA_VERSION | SCHEMA_V2 => {
                let bindings = raw.bindings.ok_or_else(|| {
                    ProfileError::Invalid(format!(
                        "schema {} profile is missing bindings",
                        raw.schema
                    ))
                })?;
                let expected = if raw.schema == LEGACY_SCHEMA_VERSION {
                    LEGACY_BINDING_COUNT
                } else {
                    CONTROL_COUNT
                };
                if bindings.len() != expected {
                    return Err(ProfileError::Invalid(format!(
                        "schema {} profile must contain {expected} bindings, got {}",
                        raw.schema,
                        bindings.len()
                    )));
                }
                let mut groups: Vec<ShortcutGroup> = (0..GROUP_COUNT).map(ShortcutGroup::default_at).collect();
                for (index, binding) in bindings.iter().take(GROUP_BINDING_COUNT).enumerate() {
                    groups[0].bindings[index] = binding.clone().map(Action::Key);
                }
                let dpi = bindings.get(DPI_CONTROL).cloned().flatten().map(Action::Key);
                (
                    groups,
                    std::array::from_fn(Layer::default_at),
                    0,
                    dpi,
                    None,
                )
            }
            SCHEMA_V3 => {
                let raw_groups = raw.groups.ok_or_else(|| {
                    ProfileError::Invalid("schema 3 profile is missing groups".into())
                })?;
                let groups = read_groups(raw_groups, true)?;
                let dpi = match raw.dpi_binding {
                    Some(value) => legacy_binding(&value)?,
                    None => None,
                };
                (
                    groups,
                    std::array::from_fn(Layer::default_at),
                    raw.active_group.unwrap_or(0),
                    dpi,
                    raw.cycle_control,
                )
            }
            SCHEMA_V4 | SCHEMA_VERSION => {
                let raw_groups = raw.groups.ok_or_else(|| {
                    ProfileError::Invalid("schema 4 profile is missing groups".into())
                })?;
                let groups = read_groups(raw_groups, false)?;
                let layers = match raw.layers {
                    Some(raw_layers) => read_layers(raw_layers)?,
                    None => std::array::from_fn(Layer::default_at),
                };
                let dpi = match raw.dpi_binding {
                    Some(value) => action_binding(&value)?,
                    None => None,
                };
                (
                    groups,
                    layers,
                    raw.active_group.unwrap_or(0),
                    dpi,
                    raw.cycle_control,
                )
            }
            other => {
                return Err(ProfileError::Invalid(format!(
                    "unsupported profile schema {other}"
                )))
            }
        };
        let (active_cluster,inactive_clusters,cluster_names)=if raw.schema==SCHEMA_VERSION {
            let active=raw.active_cluster.ok_or_else(||ProfileError::Invalid("schema 5 missing active cluster".into()))?;
            let stored=raw.inactive_clusters.ok_or_else(||ProfileError::Invalid("schema 5 missing clusters".into()))?;
            if !(CLUSTER_COUNT..=MAX_CLUSTERS).contains(&stored.len()){return Err(ProfileError::Invalid("invalid cluster count".into()));}
            let mut parsed=Vec::with_capacity(stored.len());
            for entry in stored {
                parsed.push(match entry {Some(c)=>Some(Cluster{groups:read_groups(c.groups,false)?,active_group:c.active_group,side:c.side}),None=>None});
            }
            let names=raw.cluster_names.unwrap_or_else(default_cluster_names);
            (active,parsed,names)
        } else {(0,blank_inactive_clusters(),default_cluster_names())};
        let profile = Self {
            schema: SCHEMA_VERSION,
            name: raw.name,
            groups,
            layers,
            active_group,
            active_cluster,
            inactive_clusters,
            cluster_names,
            dpi_binding,
            cycle_control,
            lighting,
        };
        profile.validate()?;
        Ok(profile)
    }
}

impl<'de> Deserialize<'de> for Profile {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawProfile::deserialize(deserializer)?;
        Profile::from_raw(raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug)]
pub enum ProfileError {
    Io(String),
    Invalid(String),
}

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProfileError::Io(e) => write!(f, "profile I/O error: {e}"),
            ProfileError::Invalid(e) => write!(f, "invalid profile: {e}"),
        }
    }
}

impl std::error::Error for ProfileError {}

/// Allowed profile names: 1-64 ASCII letters, digits, spaces, `-` and `_`.
pub fn validate_profile_name(name: &str) -> Result<(), ProfileError> {
    if name.is_empty() || name.len() > 64 {
        return Err(ProfileError::Invalid(
            "profile name must be 1-64 characters".into(),
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-' || c == '_')
    {
        return Err(ProfileError::Invalid(
            "profile name may only contain ASCII letters, digits, spaces, '-' and '_'".into(),
        ));
    }
    Ok(())
}

/// Group labels are cosmetic but stay strict: 1-24 ASCII letters, digits,
/// spaces, `-` and `_`.
pub fn validate_group_name(name: &str) -> Result<(), ProfileError> {
    if name.is_empty() || name.chars().count() > GROUP_NAME_MAX {
        return Err(ProfileError::Invalid(format!(
            "group name must be 1-{GROUP_NAME_MAX} characters"
        )));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-' || c == '_')
    {
        return Err(ProfileError::Invalid(
            "group name may only contain ASCII letters, digits, spaces, '-' and '_'".into(),
        ));
    }
    Ok(())
}

/// Profile storage rooted at a directory. Every path stays inside the root.
#[derive(Clone, Debug)]
pub struct ProfileStore {
    root: PathBuf,
}

impl ProfileStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn default_root() -> PathBuf {
        let base = if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(xdg)
        } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(home).join(".config")
        } else {
            return PathBuf::from("profiles");
        };
        profile_root_under(&base)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path_for(&self, name: &str) -> Result<PathBuf, ProfileError> {
        validate_profile_name(name)?;
        Ok(self.root.join(format!("{name}.json")))
    }

    pub fn save(&self, profile: &Profile) -> Result<PathBuf, ProfileError> {
        profile.validate()?;
        fs::create_dir_all(&self.root)
            .map_err(|e| ProfileError::Io(format!("create {}: {e}", self.root.display())))?;
        let path = self.path_for(&profile.name)?;
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() {
                return Err(ProfileError::Invalid(format!(
                    "refusing to write through symlink {}",
                    path.display()
                )));
            }
        }
        let json = serde_json::to_vec_pretty(profile)
            .map_err(|e| ProfileError::Invalid(format!("serialize profile: {e}")))?;
        let tmp = self
            .root
            .join(format!(".{}.tmp-{}", profile.name, std::process::id()));
        fs::write(&tmp, &json)
            .map_err(|e| ProfileError::Io(format!("write {}: {e}", tmp.display())))?;
        fs::rename(&tmp, &path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            ProfileError::Io(format!("rename to {}: {e}", path.display()))
        })?;
        Ok(path)
    }

    pub fn load(&self, name: &str) -> Result<Profile, ProfileError> {
        let path = self.path_for(name)?;
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| ProfileError::Io(format!("stat {}: {e}", path.display())))?;
        if meta.file_type().is_symlink() {
            return Err(ProfileError::Invalid(format!(
                "refusing to read symlink {}",
                path.display()
            )));
        }
        if meta.len() > MAX_PROFILE_BYTES {
            return Err(ProfileError::Invalid("profile file is too large".into()));
        }
        let mut text = String::new();
        fs::File::open(&path)
            .and_then(|f| f.take(MAX_PROFILE_BYTES).read_to_string(&mut text))
            .map_err(|e| ProfileError::Io(format!("read {}: {e}", path.display())))?;
        let profile: Profile = serde_json::from_str(&text)
            .map_err(|e| ProfileError::Invalid(format!("parse {}: {e}", path.display())))?;
        profile.validate()?;
        Ok(profile)
    }

    pub fn list(&self) -> Result<Vec<String>, ProfileError> {
        let mut names = Vec::new();
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(names),
            Err(e) => {
                return Err(ProfileError::Io(format!(
                    "read {}: {e}",
                    self.root.display()
                )))
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                if validate_profile_name(stem).is_ok() {
                    names.push(stem.to_string());
                }
            }
        }
        names.sort();
        Ok(names)
    }

    pub fn delete(&self, name: &str) -> Result<(), ProfileError> {
        let path = self.path_for(name)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(ProfileError::Io(format!(
                "delete {}: {e}",
                path.display()
            ))),
        }
    }
}

/// Prefer the Q Control profile directory, but keep using an existing
/// Scimitar Control directory so the rename never orphans saved profiles.
fn profile_root_under(base: &Path) -> PathBuf {
    let current = base.join(format!("{}/profiles", crate::channel().app_id()));
    let legacy = base.join("scimitar-control/profiles");
    // Only the stable channel adopts the legacy directory; the dev copy must
    // never write into the real settings.
    if crate::channel() == crate::Channel::Stable && !current.exists() && legacy.exists() {
        legacy
    } else {
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{Action, GroupAction, LayerAction};
    use crate::lighting::Rgb;

    #[test]
    fn profile_root_prefers_q_control_but_keeps_legacy_data() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        assert_eq!(profile_root_under(base), base.join("q-control/profiles"));
        fs::create_dir_all(base.join("scimitar-control/profiles")).unwrap();
        assert_eq!(
            profile_root_under(base),
            base.join("scimitar-control/profiles"),
            "existing legacy profiles are not orphaned"
        );
        fs::create_dir_all(base.join("q-control/profiles")).unwrap();
        assert_eq!(profile_root_under(base), base.join("q-control/profiles"));
    }

    #[test]
    fn name_validation_is_strict() {
        for ok in ["default", "My Profile", "a-b_c 1"] {
            assert!(validate_profile_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", "../escape", "a/b", "a.b", "a\nb", &"x".repeat(65)] {
            assert!(validate_profile_name(bad).is_err(), "{bad}");
        }
    }

    fn key(text: &str) -> Action {
        Action::Key(KeyChord::parse(text).unwrap())
    }

    #[test]
    fn schema1_profile_migrates_to_group_one() {
        let json = r#"{
            "schema": 1,
            "name": "legacy",
            "bindings": [
                "Ctrl+F13", null, null, null, null, null,
                null, null, null, null, null, "F24"
            ]
        }"#;
        let profile: Profile = serde_json::from_str(json).expect("migrate");
        assert_eq!(profile.schema, SCHEMA_VERSION);
        assert_eq!(profile.active_group(), 0);
        assert_eq!(profile.binding(0), Some(key("Ctrl+F13")));
        assert_eq!(profile.binding(11), Some(key("F24")));
        assert_eq!(profile.binding(DPI_CONTROL), None, "DPI unassigned after migration");
        assert_eq!(profile.lighting, LightingRequest::default());
        assert_eq!(profile.groups[1], ShortcutGroup::default_at(1));
        assert_eq!(profile.layers[0], Layer::default_at(0));
        profile.validate().unwrap();
    }

    #[test]
    fn schema2_profile_migrates_dpi_and_lighting() {
        let json = r##"{
            "schema": 2,
            "name": "previous",
            "bindings": ["F13", null, null, null, null, null, null, null, null, null, null, null, "F24"],
            "lighting": {"logo": "#010203", "side": "#040506"}
        }"##;
        let profile: Profile = serde_json::from_str(json).expect("migrate");
        assert_eq!(profile.schema, SCHEMA_VERSION);
        assert_eq!(profile.binding(0), Some(key("F13")));
        assert_eq!(profile.binding(DPI_CONTROL), Some(key("F24")));
        assert_eq!(profile.lighting.logo, Rgb::new(1, 2, 3));
        assert_eq!(profile.cycle_control, None);
    }

    #[test]
    fn schema3_profile_migrates_chords_to_actions() {
        let json = r##"{
            "schema": 3,
            "name": "v3",
            "active_group": 1,
            "cycle_control": 12,
            "groups": [
                {"name":"G1","color":"#c0392b","bindings":["Ctrl+F13",null,null,null,null,null,null,null,null,null,null,null]},
                {"name":"G2","color":"#2f6fc4","bindings":[null,null,null,null,"F16",null,null,null,null,null,null,null]},
                {"name":"G3","color":"#d9b02a","bindings":[null,null,null,null,null,null,null,null,null,null,null,null]}
            ],
            "dpi_binding": "F24",
            "lighting": {"logo": "#010203", "side": "#040506"}
        }"##;
        let profile: Profile = serde_json::from_str(json).expect("migrate");
        assert_eq!(profile.schema, SCHEMA_VERSION);
        assert_eq!(profile.active_group(), 1);
        assert_eq!(profile.binding(4), Some(key("F16")));
        assert_eq!(profile.binding(DPI_CONTROL), Some(key("F24")));
        assert_eq!(profile.cycle_control, Some(DPI_CONTROL));
        assert_eq!(profile.lighting.side, Rgb::new(4, 5, 6));
        // Group 1 kept its chord even though group 2 is active.
        assert_eq!(profile.groups[0].bindings[0], Some(key("Ctrl+F13")));
    }

    #[test]
    fn schema4_groups_and_layers_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(dir.path());
        let mut profile = Profile::empty("test");
        profile.group_mut(0).bindings[0] = Some(key("Ctrl+Shift+F13"));
        profile.group_mut(1).bindings[4] = Some(Action::Group(GroupAction::Next));
        profile.group_mut(2).color = Rgb::new(0x11, 0x22, 0x33);
        profile.layer_mut(0).bindings[0] = Some(key("F14"));
        profile.layer_mut(1).bindings[1] = Some(Action::Layer(LayerAction::Toggle(1)));
        profile.active_group = 1;
        profile.dpi_binding = Some(key("MediaPlayPause"));
        profile.cycle_control = Some(DPI_CONTROL);
        profile.lighting.logo = Rgb::new(1, 2, 3);
        profile.lighting.side = Rgb::new(4, 5, 6);
        let path = store.save(&profile).unwrap();
        assert!(path.ends_with("test.json"));
        assert_eq!(store.list().unwrap(), vec!["test".to_string()]);
        let loaded = store.load("test").unwrap();
        assert_eq!(loaded, profile);
        assert_eq!(loaded.active_group(), 1);
        assert_eq!(loaded.binding(4), Some(Action::Group(GroupAction::Next)));
        assert_eq!(loaded.binding(DPI_CONTROL), Some(key("MediaPlayPause")));
        assert_eq!(loaded.layer_binding(0, 0), Some(key("F14")));
        assert_eq!(
            loaded.layer_binding(1, 1),
            Some(Action::Layer(LayerAction::Toggle(1)))
        );
    }

    #[test]
    fn schema4_cluster_migration_and_roundtrip_preserve_each_cluster() {
        let mut p=Profile::empty("legacy");
        p.ensure_cluster_one();
        p.rename_group(10,"Main").unwrap();
        p.group_mut(10).bindings[0]=Some(key("F13"));
        p.set_active_group(10);
        let mut raw=serde_json::to_value(&p).unwrap();raw["schema"]=4.into();
        raw.as_object_mut().unwrap().remove("active_cluster");
        raw.as_object_mut().unwrap().remove("inactive_clusters");
        raw.as_object_mut().unwrap().remove("cluster_names");
        let mut migrated:Profile=serde_json::from_value(raw).unwrap();
        assert_eq!(migrated.groups,p.groups);assert_eq!(migrated.active_group(),10);
        assert_eq!(migrated.cluster_count(),1);
        // Additional clusters exist only after explicit user creation.
        assert_eq!(migrated.add_cluster().unwrap(),1);assert_eq!(migrated.add_cluster().unwrap(),2);
        assert!(migrated.switch_cluster(1));
        assert_eq!(migrated.groups.len(),12);assert!(migrated.groups.iter().all(|g|g.bindings.iter().all(Option::is_none)));
        migrated.group_mut(0).bindings[0]=Some(key("F14"));migrated.set_active_group(2);
        assert!(migrated.switch_cluster(2));assert!(migrated.groups.iter().all(|g|g.bindings.iter().all(Option::is_none)));
        assert!(migrated.switch_cluster(0));assert_eq!(migrated.groups,p.groups);assert_eq!(migrated.active_group(),10);
        assert_eq!(migrated.cluster_count(),3);
        let mut decoded:Profile=serde_json::from_str(&serde_json::to_string(&migrated).unwrap()).unwrap();
        assert_eq!(decoded,migrated);assert!(decoded.switch_cluster(1));assert_eq!(decoded.active_group(),2);
        assert_eq!(decoded.groups[0].bindings[0],Some(key("F14")));
        assert!(!decoded.switch_cluster(3));
        assert_eq!(decoded.add_cluster().unwrap(),3);decoded.rename_cluster(3,"Studio").unwrap();
        assert!(decoded.switch_cluster(3));assert_eq!(decoded.cluster_name(3),"Studio");
        assert!(decoded.groups.iter().all(|g|g.bindings.iter().all(Option::is_none)));
    }

    #[test]
    fn cluster_migration_keeps_original_groups_and_blank_new_slots() {
        let mut p=Profile::empty("legacy");
        p.group_mut(0).bindings[0]=Some(key("F13"));
        p.group_mut(2).color=Rgb::new(1,2,3);
        p.set_active_group(2);
        let before=p.clone();p.ensure_cluster_one();
        assert_eq!(p.groups.len(),12);assert_eq!(&p.groups[..3],&before.groups[..]);
        assert_eq!(p.active_group(),2);
        assert!(p.groups[3..].iter().all(|g|g.bindings.iter().all(Option::is_none)));
        assert_eq!(p.dpi_binding,before.dpi_binding);assert_eq!(p.lighting,before.lighting);
    }
    #[test]
    fn group_switching_changes_only_side_bindings() {
        let mut profile = Profile::empty("test");
        profile.group_mut(0).bindings[0] = Some(key("F13"));
        profile.group_mut(1).bindings[0] = Some(key("F14"));
        profile.dpi_binding = Some(key("F24"));
        assert_eq!(profile.binding(0), Some(key("F13")));
        assert!(profile.set_active_group(1));
        assert!(!profile.set_active_group(1));
        assert_eq!(profile.binding(0), Some(key("F14")));
        assert_eq!(profile.binding(DPI_CONTROL), Some(key("F24")));
        assert_eq!(profile.cycle_group(), 2);
        assert_eq!(profile.cycle_group(), 0);
    }

    #[test]
    fn new_groups_round_trip_and_cycle_without_changing_originals() {
        let mut p=Profile::empty("test");
        p.groups[0].bindings[10]=Some(Action::DiscordChatGptMicSwitch);
        let before=p.groups.clone();
        let g=p.add_group().unwrap(); assert_eq!(g,3); assert_eq!(&p.groups[..3],before.as_slice());
        p.rename_group(g,"Calls").unwrap(); assert!(p.set_active_group(g));
        let loaded:Profile=serde_json::from_value(serde_json::to_value(&p).unwrap()).unwrap();
        assert_eq!(loaded,p); assert_eq!(p.cycle_group(),0);
        while p.groups.len()<MAX_GROUPS { p.add_group().unwrap(); } assert!(p.add_group().is_err());
    }

    #[test]
    fn malformed_profiles_are_rejected() {
        let legacy_wrong = r#"{"schema":1,"name":"x","bindings":[null,null]}"#;
        assert!(serde_json::from_str::<Profile>(legacy_wrong).is_err());

        let v2_wrong = r#"{"schema":2,"name":"x","bindings":[null]}"#;
        assert!(serde_json::from_str::<Profile>(v2_wrong).is_err());

        let unknown = r#"{"schema":99,"name":"x","bindings":[]}"#;
        assert!(serde_json::from_str::<Profile>(unknown).is_err());

        let two_groups = r##"{"schema":3,"name":"x","groups":[
            {"name":"a","color":"#112233","bindings":[]},
            {"name":"b","color":"#112233","bindings":[]}
        ]}"##;
        assert!(serde_json::from_str::<Profile>(two_groups).is_err());

        let bad_action = r##"{"schema":4,"name":"x","groups":[
            {"name":"a","color":"#112233","bindings":[{"type":"shell","value":"rm"}]},
            {"name":"b","color":"#112233","bindings":[]},
            {"name":"c","color":"#112233","bindings":[]}
        ]}"##;
        assert!(serde_json::from_str::<Profile>(bad_action).is_err());

        let mut few_layers = serde_json::to_value(Profile::empty("x")).unwrap();
        few_layers["layers"] = serde_json::json!([]);
        assert!(serde_json::from_value::<Profile>(few_layers).is_err());

        let mut bad_active = serde_json::to_value(Profile::empty("x")).unwrap();
        bad_active["active_group"] = 9.into();
        assert!(serde_json::from_value::<Profile>(bad_active).is_err());

        let mut bad_cycle = serde_json::to_value(Profile::empty("x")).unwrap();
        bad_cycle["cycle_control"] = 99.into();
        assert!(serde_json::from_value::<Profile>(bad_cycle).is_err());

        let mut bad = Profile::empty("test");
        bad.schema = 99;
        let dir = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(dir.path());
        assert!(store.save(&bad).is_err());
        assert!(store.load("../test").is_err());
    }
}
