use std::sync::Arc;

use crate::outside::{Change, OutsideHost, Packet, Surfaces};
use crate::{OutsideEvent, OutsideFrame, RenderError};

pub struct Light {
    surfaces: Surfaces,
    packet: Packet,
    events: Vec<OutsideEvent>,
    textures: egui::TexturesDelta,
    previews: crate::preview::Cache,
    egui: Option<egui_wgpu::Renderer>,
    format: Option<wgpu::TextureFormat>,
    lost: crate::device_lost::DeviceLost,
    index: u64,
    open: Vec<u64>,
    queue: wgpu::Queue,
    device: wgpu::Device,
    adapter: wgpu::Adapter,
    instance: wgpu::Instance,
}

const ERRORS_TOLD: u32 = 8;

fn rank(adapter: &wgpu::Adapter) -> u8 {
    match adapter.get_info().device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        _ => 2,
    }
}

impl Light {
    pub fn new() -> Result<Light, RenderError> {
        let instance = crate::main_thread::shared_instance().ok_or_else(|| RenderError::NoAdapter("no instance kept".into()))?;
        let adapter = pollster::block_on(instance.enumerate_adapters(crate::BACKENDS))
            .into_iter()
            .min_by_key(rank)
            .ok_or_else(|| RenderError::NoAdapter("none listed".into()))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("aurora interface"),
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .map_err(|e| RenderError::Device(e.to_string()))?;
        let told = std::sync::atomic::AtomicU32::new(0);
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            if told.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < ERRORS_TOLD {
                log::error!("interface renderer: wgpu error: {e}");
            }
        }));
        let lost = crate::device_lost::DeviceLost::default();
        let on_lost = lost.clone();
        device.set_device_lost_callback(move |reason, message| {
            if reason != wgpu::DeviceLostReason::Destroyed {
                on_lost.set_by("callback");
                log::error!("interface renderer lost ({reason:?}): {message}");
            }
        });
        let info = adapter.get_info();
        log::info!("interface renderer: {} ({:?})", info.name, info.backend);
        Ok(Light {
            surfaces: Surfaces::default(),
            packet: Packet::default(),
            events: Vec::new(),
            textures: egui::TexturesDelta::default(),
            previews: crate::preview::Cache::default(),
            egui: None,
            format: None,
            lost,
            index: 0,
            open: Vec::new(),
            queue,
            device,
            adapter,
            instance,
        })
    }

    pub fn lost(&self) -> bool {
        self.lost.get()
    }

    pub fn textures(&mut self, delta: egui::TexturesDelta) {
        self.textures.append(delta);
    }

    pub fn present(&mut self) {
        let (Some(format), Some(egui)) = (self.format, self.egui.as_mut()) else {
            return;
        };
        let textures = std::mem::take(&mut self.textures);
        for (id, deltas) in &textures.set {
            for delta in deltas.iter() {
                egui.update_texture(&self.device, &self.queue, *id, delta);
            }
        }
        self.surfaces
            .take(&self.device, &self.adapter, format, std::mem::take(&mut self.packet));
        self.index += 1;
        self.surfaces.draw(
            &self.device,
            &self.queue,
            &self.lost,
            egui,
            &mut self.previews,
            None,
            None,
            self.index,
        );
        for id in &textures.free {
            egui.free_texture(id);
        }
        self.events.extend(self.surfaces.take_events());
    }
}

impl OutsideHost for Light {
    fn open_outside<W>(&mut self, key: u64, window: Arc<W>, width: u32, height: u32, sync: bool) -> Result<(), RenderError>
    where
        W: wgpu::rwh::HasWindowHandle + wgpu::rwh::HasDisplayHandle + Send + Sync + 'static,
    {
        // SAFETY: `window` is kept with the surface (`Change::Open::keep`)
        // and dropped after it, so its display and window outlive the
        // surface made from their raw handles.
        let surface = unsafe {
            let target =
                wgpu::SurfaceTargetUnsafe::from_display_and_window(&*window, &*window).map_err(|e| RenderError::Surface(e.to_string()))?;
            self.instance.create_surface_unsafe(target)
        }
        .map_err(|e| RenderError::Surface(e.to_string()))?;
        if self.egui.is_none() {
            let caps = surface.get_capabilities(&self.adapter);
            let format = caps
                .formats
                .iter()
                .copied()
                .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
                .or_else(|| caps.formats.first().copied())
                .ok_or_else(|| RenderError::Surface("no surface formats".into()))?;
            self.egui = Some(egui_wgpu::Renderer::new(&self.device, format, Default::default()));
            self.format = Some(format);
        }
        self.open.push(key);
        self.packet.changes.push(Change::Open {
            key,
            surface,
            keep: window,
            width,
            height,
            sync,
        });
        Ok(())
    }

    fn close_outside(&mut self, key: u64) {
        self.open.retain(|k| *k != key);
        self.packet.frames.retain(|(k, _)| *k != key);
        self.packet.changes.push(Change::Close(key));
    }

    fn draw_outside(&mut self, key: u64, mut frame: OutsideFrame) {
        self.textures.append(std::mem::take(&mut frame.ui.textures_delta));
        self.packet.hand(key, frame);
    }

    fn outside_events(&mut self) -> Vec<OutsideEvent> {
        std::mem::take(&mut self.events)
    }

    fn max_texture_side(&self) -> usize {
        self.device.limits().max_texture_dimension_2d as usize
    }
}
