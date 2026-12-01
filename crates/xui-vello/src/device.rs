//! Choosing the device everything is drawn on: the app's windows and what its
//! own GPU painters draw.
//!
//! wgpu ranks adapters by what they are, not by what they can do. Here an
//! adapter must do all that xui needs, and one that also does all the app asks
//! for goes before one the platform would rather be drawn with. What wgpu calls
//! an adapter is a GPU through one API, so a GPU is tried through each.

use std::fmt;
use std::sync::Arc;

use xui_shell::SurfaceTarget;

use crate::VelloBackendError;

/// Vello renders into this; the blit pass reads it.
pub(crate) const SCENE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// What an app's own GPU painters ask of the device, beyond what xui needs:
/// a canvas painter that samples arrays of textures, say.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeviceNeeds {
    pub features: wgpu::Features,
    /// Each limit is the better of this and what xui asks for.
    pub limits: wgpu::Limits,
    pub otherwise: Otherwise,
}

/// What becomes of an app whose needs no GPU meets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Otherwise {
    /// The device is opened without any of them, which
    /// [`DeviceChoice::met`] tells.
    #[default]
    Plain,
    /// There is no device.
    Fail,
}

/// The adapter a device was opened on, and why not another.
///
/// The runners provide it as a context, before the app's root mounts.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceChoice {
    pub adapter: wgpu::AdapterInfo,
    /// Whether the device gives all of the app's [`DeviceNeeds`].
    pub met: bool,
    /// Adapters looked at that could not be had with the app's needs. One
    /// that was not looked at is not here.
    pub rejected: Vec<Rejected>,
}

/// An adapter that was not chosen.
#[derive(Debug, Clone, PartialEq)]
pub struct Rejected {
    pub adapter: wgpu::AdapterInfo,
    pub why: Refusal,
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let wgpu::AdapterInfo { name, backend, .. } = &self.adapter;
        write!(f, "{name} ({backend}): {}", self.why)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// It cannot show anything in the window.
    Surface,
    /// Vello cannot draw into a texture of its.
    SceneFormat,
    /// It lacks these.
    Features(wgpu::Features),
    Limit {
        name: &'static str,
        needed: u64,
        has: u64,
    },
    /// Its driver did not open the device after all.
    Device(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Surface => f.write_str("cannot present to the window"),
            Self::SceneFormat => f.write_str("cannot render Vello output"),
            Self::Features(missing) => {
                f.write_str("lacks ")?;
                for (index, (name, _)) in missing.iter_names().enumerate() {
                    write!(f, "{}{name}", if index == 0 { "" } else { ", " })?;
                }
                Ok(())
            }
            Self::Limit { name, needed, has } => write!(f, "{name} is {has}, not {needed}"),
            Self::Device(error) => write!(f, "the device did not open: {error}"),
        }
    }
}

/// A device, and what it was opened from.
pub(crate) struct Opened {
    pub instance: wgpu::Instance,
    pub surface: Option<wgpu::Surface<'static>>,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub choice: DeviceChoice,
}

/// What a device has to give.
#[derive(Debug, Clone)]
struct Asked {
    features: wgpu::Features,
    limits: wgpu::Limits,
}

impl Asked {
    /// What xui needs alone.
    fn plain() -> Self {
        Self {
            features: wgpu::Features::empty(),
            limits: wgpu::Limits::default(),
        }
    }

    /// What xui and the app need, together.
    fn with(self, needs: &DeviceNeeds) -> Self {
        Self {
            features: self.features | needs.features,
            limits: self.limits.or_better_values_from(&needs.limits),
        }
    }

    /// Why something with `features` and `limits` cannot give it.
    fn refusal(&self, features: wgpu::Features, limits: &wgpu::Limits) -> Option<Refusal> {
        let missing = self.features - features;
        if !missing.is_empty() {
            return Some(Refusal::Features(missing));
        }
        let mut refusal = None;
        self.limits
            .check_limits_with_fail_fn(limits, true, |name, needed, has| {
                refusal = Some(Refusal::Limit { name, needed, has });
            });
        refusal
    }
}

/// One way through the candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pass {
    /// Software rasterizers, or GPUs.
    software: bool,
    /// With the app's needs, or without.
    needs: bool,
}

/// The passes in order. A GPU without the app's needs goes before a rasterizer
/// with them: everything would be slow for the sake of some of it.
fn passes(needs: &DeviceNeeds) -> Vec<Pass> {
    let plain = needs.otherwise == Otherwise::Plain && *needs != DeviceNeeds::default();
    [false, true]
        .into_iter()
        .flat_map(|software| [true, false].map(|needs| Pass { software, needs }))
        .filter(|pass| pass.needs || plain)
        .collect()
}

/// Adapters of one instance, the better ones first.
struct Group {
    instance: wgpu::Instance,
    surface: Option<wgpu::Surface<'static>>,
    adapters: Vec<wgpu::Adapter>,
}

impl Group {
    async fn open(
        backends: wgpu::Backends,
        window: Option<&Arc<dyn SurfaceTarget>>,
    ) -> Result<Self, VelloBackendError> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        descriptor.backends = backends;
        let instance = wgpu::Instance::new(descriptor);
        let surface = window
            .map(|window| instance.create_surface(window.clone()))
            .transpose()?;
        let mut adapters = instance.enumerate_adapters(backends).await;
        // Through OpenGL an adapter may only be found by its surface.
        if adapters.is_empty() {
            let options = wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: surface.as_ref(),
                ..Default::default()
            };
            adapters.push(instance.request_adapter(&options).await?);
        }
        // Stable, so what is alike stays in wgpu's order of APIs.
        adapters.sort_by_key(|adapter| rank(adapter.get_info().device_type));
        Ok(Self {
            instance,
            surface,
            adapters,
        })
    }

    /// What keeps xui itself from drawing on `adapter`.
    fn unusable(&self, adapter: &wgpu::Adapter) -> Option<Refusal> {
        let presents = |surface| adapter.is_surface_supported(surface);
        if !self.surface.as_ref().is_none_or(presents) {
            return Some(Refusal::Surface);
        }
        let usages = adapter
            .get_texture_format_features(SCENE_FORMAT)
            .allowed_usages;
        let needed = wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING;
        (!usages.contains(needed)).then_some(Refusal::SceneFormat)
    }
}

/// As `PowerPreference::HighPerformance` has them.
fn rank(kind: wgpu::DeviceType) -> u8 {
    match kind {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::Other => 2,
        wgpu::DeviceType::VirtualGpu => 3,
        wgpu::DeviceType::Cpu => 4,
    }
}

/// The APIs to look for adapters through, those of one group together.
///
/// On Windows Direct3D 12 goes first for a window, unless `WGPU_BACKEND` says
/// what to use. The compositor takes a window's frames from DXGI, and drivers
/// do not always get a Vulkan or an OpenGL swapchain's there: with the display
/// off -- a machine used from afar -- they are dropped, the window stays blank,
/// and presenting does not wait.
fn groups(window: bool) -> Vec<wgpu::Backends> {
    let all = wgpu::InstanceDescriptor::new_without_display_handle_from_env().backends;
    if cfg!(windows) && window && std::env::var_os("WGPU_BACKEND").is_none() {
        vec![wgpu::Backends::DX12, all - wgpu::Backends::DX12]
    } else {
        vec![all]
    }
}

/// Opens the device to draw `window` on, or with none a device to draw
/// offscreen. `optional` is turned on for an adapter that has all of it, and
/// has no say in which that is.
pub(crate) async fn open(
    window: Option<&Arc<dyn SurfaceTarget>>,
    needs: &DeviceNeeds,
    optional: wgpu::Features,
) -> Result<Opened, VelloBackendError> {
    let backends = groups(window.is_some());
    // Opened when they are come to: loading an API takes a while.
    let mut groups: Vec<Option<Group>> = Vec::new();
    let mut rejected: Vec<Rejected> = Vec::new();
    let mut reject = |adapter: &wgpu::Adapter, why: Refusal| {
        let new = Rejected {
            adapter: adapter.get_info(),
            why,
        };
        log::info!("not drawing with {new}");
        if !rejected.contains(&new) {
            rejected.push(new);
        }
        rejected.clone()
    };
    let mut all = Vec::new();
    let mut failure = None;

    for pass in passes(needs) {
        let asked = match pass.needs {
            true => Asked::plain().with(needs),
            false => Asked::plain(),
        };
        for (index, &backends) in backends.iter().enumerate() {
            if index == groups.len() {
                groups.push(match Group::open(backends, window).await {
                    Ok(group) => Some(group),
                    Err(error) => {
                        log::info!("not drawing with {backends:?}: {error}");
                        failure.get_or_insert(error);
                        None
                    }
                });
            }
            let Some(group) = &groups[index] else {
                continue;
            };
            let mut found = None;
            for adapter in &group.adapters {
                let software = adapter.get_info().device_type == wgpu::DeviceType::Cpu;
                if software != pass.software {
                    continue;
                }
                let refusal = group
                    .unusable(adapter)
                    .or_else(|| asked.refusal(adapter.features(), &adapter.limits()));
                if let Some(why) = refusal {
                    all = reject(adapter, why);
                    continue;
                }
                let optional = match adapter.features().contains(optional) {
                    true => optional,
                    false => wgpu::Features::empty(),
                };
                let descriptor = wgpu::DeviceDescriptor {
                    label: Some("xui-vello device"),
                    memory_hints: match window {
                        Some(_) => wgpu::MemoryHints::Performance,
                        None => wgpu::MemoryHints::default(),
                    },
                    required_features: asked.features | optional,
                    required_limits: asked.limits.clone(),
                    ..Default::default()
                };
                match adapter.request_device(&descriptor).await {
                    Ok(opened) => {
                        found = Some((adapter.clone(), opened));
                        break;
                    }
                    Err(error) => all = reject(adapter, Refusal::Device(error.to_string())),
                }
            }
            if let Some((adapter, (device, queue))) = found {
                let group = groups.swap_remove(index).expect("looked through above");
                return Ok(Opened {
                    instance: group.instance,
                    surface: group.surface,
                    choice: DeviceChoice {
                        adapter: adapter.get_info(),
                        met: pass.needs,
                        rejected: all,
                    },
                    adapter,
                    device,
                    queue,
                });
            }
        }
    }
    match failure {
        Some(error) if all.is_empty() => Err(error),
        _ => Err(VelloBackendError::NoDevice(all)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARRAYS: wgpu::Features = wgpu::Features::TEXTURE_BINDING_ARRAY;

    fn needs(otherwise: Otherwise) -> DeviceNeeds {
        DeviceNeeds {
            features: ARRAYS,
            otherwise,
            ..Default::default()
        }
    }

    fn order(needs: &DeviceNeeds) -> Vec<(bool, bool)> {
        passes(needs)
            .into_iter()
            .map(|pass| (pass.software, pass.needs))
            .collect()
    }

    #[test]
    fn needs_go_before_none_and_gpus_before_rasterizers() {
        assert_eq!(
            order(&needs(Otherwise::Plain)),
            [(false, true), (false, false), (true, true), (true, false)]
        );
    }

    #[test]
    fn an_app_that_cannot_do_without_is_not_given_less() {
        assert_eq!(
            order(&needs(Otherwise::Fail)),
            [(false, true), (true, true)]
        );
    }

    #[test]
    fn an_app_that_asks_for_nothing_is_gone_through_once() {
        assert_eq!(
            order(&DeviceNeeds::default()),
            [(false, true), (true, true)]
        );
    }

    #[test]
    fn together_each_limit_is_the_better_of_the_two() {
        let asked = Asked {
            features: wgpu::Features::FLOAT32_FILTERABLE,
            limits: wgpu::Limits {
                max_texture_dimension_2d: 16384,
                min_uniform_buffer_offset_alignment: 256,
                ..Default::default()
            },
        };
        let both = asked.with(&DeviceNeeds {
            features: ARRAYS,
            limits: wgpu::Limits {
                max_texture_dimension_2d: 4096,
                min_uniform_buffer_offset_alignment: 64,
                max_binding_array_elements_per_shader_stage: 16,
                ..Default::default()
            },
            ..Default::default()
        });
        assert_eq!(both.features, ARRAYS | wgpu::Features::FLOAT32_FILTERABLE);
        assert_eq!(both.limits.max_texture_dimension_2d, 16384);
        assert_eq!(both.limits.min_uniform_buffer_offset_alignment, 64);
        assert_eq!(both.limits.max_binding_array_elements_per_shader_stage, 16);
    }

    #[test]
    fn a_refusal_says_what_is_missing() {
        let asked = Asked::plain().with(&DeviceNeeds {
            features: ARRAYS,
            limits: wgpu::Limits {
                max_binding_array_elements_per_shader_stage: 16,
                ..Default::default()
            },
            ..Default::default()
        });
        let has = wgpu::Limits::default();
        let lacks = asked.refusal(wgpu::Features::empty(), &has).unwrap();
        assert_eq!(lacks, Refusal::Features(ARRAYS));
        assert_eq!(lacks.to_string(), "lacks TEXTURE_BINDING_ARRAY");
        let short = asked.refusal(ARRAYS, &has).unwrap();
        assert_eq!(
            short.to_string(),
            "max_binding_array_elements_per_shader_stage is 0, not 16"
        );
        assert_eq!(asked.refusal(ARRAYS, &asked.limits), None);
    }
}
