//! Hyprland's overlay surfaces: one layer-shell surface per monitor on the overlay layer, drawn
//! from shared memory and kept mapped while hidden.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use crate::host::OverlayEvent;

use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, Region};
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer as Level, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use wayland_client::backend::ObjectId;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_shm, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};

use crate::host::{HostError, OVERLAY_TITLE, OverlayFrame};

use super::hyprland;
use super::place::{self, Configure, Seat};

type Outputs = Mutex<Vec<(String, wl_output::WlOutput)>>;

fn failed(cause: impl std::fmt::Display) -> HostError {
    HostError::Unsupported(format!(
        "The status overlay could not open a layer surface: {cause}."
    ))
}

struct Surface {
    layer: LayerSurface,
    /// When the first configure is still outstanding.
    since: Option<std::time::Instant>,
    configures: Vec<Configure>,
}

/// The overlay's layer surface, made and drawn on the overlay's thread; its events are read on a
/// thread of their own and handed over.
pub struct Layer {
    conn: Connection,
    queue: QueueHandle<Events>,
    compositor: CompositorState,
    shell: LayerShell,
    pool: SlotPool,
    /// The outputs' integer scale; a fractional one rounds up and the compositor scales down.
    scale: i32,
    /// In points.
    size: (u32, u32),
    outputs: Arc<Outputs>,
    surfaces: HashMap<Option<wl_output::WlOutput>, Surface>,
    /// The output for this show. `None` lets Hyprland place the surface.
    target: Option<wl_output::WlOutput>,
    configures: Arc<Mutex<mpsc::Receiver<(ObjectId, Configure)>>>,
    /// The overlay thread hears when the event thread's connection ends, or a show is still placing.
    events: mpsc::Sender<OverlayEvent>,
}

impl Layer {
    pub fn open(
        width: f32,
        height: f32,
        events: mpsc::Sender<OverlayEvent>,
    ) -> Result<Self, HostError> {
        let conn = Connection::connect_to_env().map_err(failed)?;
        let (globals, mut queue_events) = registry_queue_init::<Events>(&conn).map_err(failed)?;
        let queue = queue_events.handle();
        let compositor = CompositorState::bind(&globals, &queue).map_err(failed)?;
        let shell = LayerShell::bind(&globals, &queue).map_err(failed)?;
        let shm = Shm::bind(&globals, &queue).map_err(failed)?;
        let (sender, configures) = mpsc::channel();
        let outputs = Arc::new(Mutex::new(Vec::new()));
        let mut state = Events {
            registry: RegistryState::new(&globals),
            output: OutputState::new(&globals, &queue),
            shm,
            configures: sender,
            outputs: outputs.clone(),
        };
        // The second round trip brings each output's scale.
        for _ in 0..2 {
            queue_events.roundtrip(&mut state).map_err(failed)?;
        }
        let scale = state
            .output
            .outputs()
            .filter_map(|output| state.output.info(&output))
            .map(|info| info.scale_factor)
            .max()
            .unwrap_or(1)
            .max(1);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the overlay is 460 by 200 integral points, both positive and within u32"
        )]
        let size = (width.round() as u32, height.round() as u32);
        #[expect(clippy::cast_sign_loss, reason = "a scale of at least 1")]
        let bytes = (size.0 * size.1 * 4) as usize * (scale * scale) as usize;
        // Two frames' room: one the compositor holds while the next is drawn.
        let pool = SlotPool::new(2 * bytes, &state.shm).map_err(failed)?;
        let report = events.clone();
        std::thread::Builder::new()
            .name("overlay-wayland".to_owned())
            .spawn(move || {
                while queue_events.blocking_dispatch(&mut state).is_ok() {}
                let _ = report.send(OverlayEvent::Lost(
                    "The status overlay lost its Wayland connection.".to_owned(),
                ));
            })
            .map_err(failed)?;
        Ok(Self {
            conn,
            queue,
            compositor,
            shell,
            pool,
            scale,
            size,
            outputs,
            surfaces: HashMap::new(),
            target: None,
            configures: Arc::new(Mutex::new(configures)),
            events,
        })
    }

    #[expect(clippy::cast_precision_loss, reason = "a small integer scale")]
    pub fn scale(&self) -> f32 {
        self.scale as f32
    }

    pub fn place(&mut self) {
        self.target = hyprland::focused().and_then(|name| {
            self.outputs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, output)| output.clone())
        });
        self.drop_closed();
    }

    pub fn show(&mut self, frame: &OverlayFrame) -> Result<(), HostError> {
        self.step(frame, true)
    }

    pub fn present(&mut self, frame: &OverlayFrame) -> Result<(), HostError> {
        self.step(frame, false)
    }

    /// One placement decision, then the pixels. `show` may make the surface; `present` only draws
    /// on the one already placed. A configure still outstanding leaves it unplaced, so the caller
    /// retries later instead of waiting here.
    fn step(&mut self, frame: &OverlayFrame, show: bool) -> Result<(), HostError> {
        self.drain();
        let (_, step) = match self.surfaces.get_mut(&self.target) {
            None => place::show_step(Seat::None, []),
            Some(surface) => {
                let seat = surface.since.map_or(Seat::Placed, |since| Seat::Pending {
                    waited: since.elapsed(),
                });
                place::show_step(seat, surface.configures.drain(..))
            }
        };
        match step {
            place::Step::Create if show => {
                self.make_surface()?;
                return self.step(frame, false);
            }
            place::Step::NotYet => return Err(failed("the layer surface is not placed yet")),
            place::Step::Create => return Err(failed("Hyprland did not place it")),
            place::Step::Attach { gave_up: true } => {
                // Keep the surface: a later show draws onto it instead of leaving another layer.
                if let Some(surface) = self.surfaces.get_mut(&self.target) {
                    surface.since = None;
                }
                return Err(failed("Hyprland did not place it"));
            }
            place::Step::Closed => {
                self.surfaces.remove(&self.target);
                return Err(failed("the layer surface closed"));
            }
            place::Step::Attach { gave_up: false } => {}
        }
        let Some(surface) = self.surfaces.get_mut(&self.target) else {
            return Err(failed("Hyprland did not place it"));
        };
        surface.since = None;
        let layer = &surface.layer;
        let (width, height) = (
            i32::try_from(frame.width).map_err(failed)?,
            i32::try_from(frame.height).map_err(failed)?,
        );
        let (buffer, pixels) = self
            .pool
            .create_buffer(width, height, width * 4, wl_shm::Format::Argb8888)
            .map_err(failed)?;
        pixels.copy_from_slice(&frame.bgra);
        let surface = layer.wl_surface();
        surface.damage_buffer(0, 0, width, height);
        buffer.attach_to(surface).map_err(failed)?;
        layer.commit();
        self.conn.flush().map_err(failed)
    }

    /// Commits a new layer surface and waits for the compositor to place it.
    fn make_surface(&mut self) -> Result<(), HostError> {
        let surface = self.compositor.create_surface(&self.queue);
        surface.set_buffer_scale(self.scale);
        // An empty input region: clicks reach the windows below, as the overlay takes none here.
        let empty = Region::new(&self.compositor).map_err(failed)?;
        surface.set_input_region(Some(empty.wl_region()));
        let layer = self.shell.create_layer_surface(
            &self.queue,
            surface,
            Level::Overlay,
            Some(OVERLAY_TITLE),
            self.target.as_ref(),
        );
        layer.set_anchor(Anchor::TOP);
        layer.set_size(self.size.0, self.size.1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.commit();
        self.conn.flush().map_err(failed)?;
        self.surfaces.insert(
            self.target.clone(),
            Surface {
                layer,
                since: Some(std::time::Instant::now()),
                configures: Vec::new(),
            },
        );
        let _ = self.events.send(OverlayEvent::Pending);
        Ok(())
    }

    /// Keeps placed surfaces mapped with transparent 1×1-point buffers to preserve keyboard focus.
    pub fn hide(&mut self) {
        self.drop_closed();
        let side = self.scale;
        for surface in self.surfaces.values() {
            if surface.since.is_some() {
                continue;
            }
            let Ok((buffer, pixels)) =
                self.pool
                    .create_buffer(side, side, side * 4, wl_shm::Format::Argb8888)
            else {
                continue;
            };
            pixels.fill(0);
            let wl = surface.layer.wl_surface();
            wl.damage_buffer(0, 0, side, side);
            if buffer.attach_to(wl).is_err() {
                continue;
            }
            surface.layer.commit();
        }
        let _ = self.conn.flush();
    }

    fn drain(&mut self) {
        let guard = self
            .configures
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (id, change) in guard.try_iter() {
            if let Some(surface) = self
                .surfaces
                .values_mut()
                .find(|surface| surface.layer.wl_surface().id() == id)
            {
                surface.configures.push(change);
            }
        }
    }

    /// Drops a surface the compositor closed while it was hidden; its next show makes a new one.
    fn drop_closed(&mut self) {
        self.drain();
        self.surfaces
            .retain(|_, surface| surface.configures.last() != Some(&Configure::Closed));
    }
}

/// The state the event thread dispatches into.
struct Events {
    registry: RegistryState,
    output: OutputState,
    shm: Shm,
    configures: mpsc::Sender<(ObjectId, Configure)>,
    outputs: Arc<Outputs>,
}

impl Events {
    fn refresh_outputs(&self, removing: Option<&wl_output::WlOutput>) {
        *self.outputs.lock().unwrap_or_else(PoisonError::into_inner) = self
            .output
            .outputs()
            .filter(|output| Some(output) != removing)
            .filter_map(|output| self.output.info(&output)?.name.map(|name| (name, output)))
            .collect();
    }
}

impl LayerShellHandler for Events {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        let _ = self
            .configures
            .send((layer.wl_surface().id(), Configure::Closed));
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        _: LayerSurfaceConfigure,
        _: u32,
    ) {
        let _ = self
            .configures
            .send((layer.wl_surface().id(), Configure::Ready));
    }
}

impl CompositorHandler for Events {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for Events {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.refresh_outputs(None);
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {
        self.refresh_outputs(None);
    }

    fn output_destroyed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        // SCTK removes the output after this callback.
        self.refresh_outputs(Some(&output));
    }
}

impl ShmHandler for Events {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Events {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}

delegate_registry!(Events);
smithay_client_toolkit::delegate_dispatch2!(Events);
