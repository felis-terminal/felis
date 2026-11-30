//! The winit `ApplicationHandler` implementation for `App`.

use felis_client_core::protocol::{AttentionSource, SourceRect};
use felis_client_core::{
    config::ShaderEvent,
    cursor_trail::TrailMetrics,
    frame_clocks::{CursorFacts, WakeInput},
    pull::RedrawTurn,
    renderer_effect::{RendererEffect, renderer_effect},
};

use super::{
    ActiveEventLoop, App, AppEvent, ApplicationHandler, Arc, ClosedOutcome, ControlFlow, DragState,
    Duration, ElementState, FontSource, FrameInput, GridMsg, ImageData, ImageId, ImageMsg,
    ImageSource, Ime, InputMsg, Instant, KeyEvent, Modifiers, MouseAction, MouseButton,
    MouseScrollDelta, Outbox, PipeState, PressRouting, RenderError, Renderer, SearchDirection,
    SearchHitRecord, SearchToClientMsg, SearchUiMode, Selection, SelectionMode, SessionHex,
    SurfaceError, SurfaceTarget, SwitchState, TrailState, WheelEncoding, WindowEvent, WindowId,
    activation_matches_preview, activation_target, apply_option_as_alt, apply_window_backdrop,
    compose_window_title, daemon_closed_outcome, error, forwarded_press_dismisses_selection,
    grid_change_invalidates_selection, grid_msg_moves_hover_target, ime_commit_bytes, info, input,
    map_button, mem, open_url, should_start_selection, warn, wheel_arrow_bytes, wheel_buttons,
    wheel_encoding_for, wheel_pixels_to_rows, wheel_starts_new_stream, wheel_y_ticks,
    wheel_zoom_delta_px, window_attributes,
};
use crate::option_compose;
use crate::window_input::{ImeInput, KeyPress, WheelDelta, WindowInput};
use crate::winit_keys;

fn apply_renderer_effect(renderer: &mut Renderer, effect: RendererEffect) {
    match effect {
        RendererEffect::ThemeOverride { channel, rgb } => {
            renderer.apply_theme_override(channel, rgb);
        }
        RendererEffect::PaletteOverride { index, rgb } => {
            renderer.apply_palette_override(index, rgb);
        }
        RendererEffect::ResetPalette => renderer.reset_palette_overrides(),
        RendererEffect::ResetSessionColors => renderer.reset_session_colors(),
        RendererEffect::ReverseVideo(on) => renderer.set_reverse_video(on),
    }
}

/// A newtype because the trait belongs to the renderer and the shadow to
/// client-core, which sits above the renderer in the dependency order.
struct ShadowImages<'a>(&'a felis_client_core::ImageShadow);

impl ImageSource for ShadowImages<'_> {
    fn image_data(&self, id: ImageId) -> Option<ImageData<'_>> {
        let img = self.0.image(id).filter(|img| img.is_drawable())?;
        Some(ImageData {
            width: img.width,
            height: img.height,
            format: img.format,
            pixels: img.pixels(),
            generation: img.generation(),
        })
    }

    fn edits_since(&self, id: ImageId, generation: u64, out: &mut Vec<SourceRect>) -> bool {
        self.0.edits_since(id, generation, out)
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.renderer.is_some() {
            return;
        }
        let attrs = window_attributes(
            compose_window_title(self.title_prefix.as_deref(), "felis"),
            self.decorations,
            self.transparent,
            self.window_class.as_deref(),
        );
        let attrs = std::mem::take(&mut self.startup_token).apply(event_loop, attrs);
        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(err) => {
                error!(?err, "create_window failed; exiting");
                event_loop.exit();
                return;
            }
        };
        // Insertion order does NOT decide who composites on top on macOS:
        // AppKit re-sorts the sibling order on every layout pass, so
        // `macos_window`'s zPosition fix is what keeps the terminal above
        // the backdrop.
        self.a11y.attach(event_loop, &window);
        window.set_visible(true);
        apply_window_backdrop(window.as_ref(), self.backdrop, self.transparent);
        apply_option_as_alt(window.as_ref(), self.macos_option_as_alt);
        let size = window.inner_size();
        // Before building the renderer, so `font_size_physical_px` already
        // reflects it: otherwise a Retina display rasterizes glyphs at half
        // size and the `pixel_w/pixel_h` shipped via TIOCGWINSZ advertises
        // sub-resolution cells that producers like yazi pre-scale to.
        self.scale_factor = window.scale_factor();
        let mut renderer_cfg = self.renderer_cfg.clone();
        renderer_cfg.font_size_physical_px = Some(self.font_size_physical_px());
        let mut warmup = self.warmup.take();
        let built = self
            .runtime
            .block_on(SurfaceTarget::for_window(
                window.clone(),
                size.width,
                size.height,
                renderer_cfg.theme.background_opacity,
                warmup.as_mut(),
            ))
            .and_then(|(ctx, surface)| {
                let fonts = warmup
                    .as_mut()
                    .map_or(FontSource::Discover, FontSource::Warm);
                Renderer::new(&ctx, &renderer_cfg, fonts, surface.format())
                    .map(|renderer| (renderer, surface))
            });
        let (renderer, surface) = match built {
            Ok(built) => built,
            Err(err) => {
                error!(?err, "renderer init failed; exiting");
                event_loop.exit();
                return;
            }
        };
        // Only now does the wgpu surface's CAMetalLayer exist, so this is
        // the earliest the chrome repair can run.
        #[cfg(target_os = "macos")]
        if self.transparent {
            crate::macos_window::fix_translucent_layer_stack(window.as_ref());
        }
        info!(
            width = size.width,
            height = size.height,
            scale_factor = self.scale_factor,
            cell_w = renderer.cell_metrics().width,
            cell_h = renderer.cell_metrics().height,
            "window + surface ready"
        );
        // The RSS jump between `config-loaded` and here is the GPU / driver
        // footprint the heap profiler can't see.
        mem::log_rss("renderer-ready");
        // `FELIS_STARTUP_EXIT_MS`: exit after the first painted frame so a
        // non-interactive run captures the warmed-up RSS and writes the
        // `dhat-heap` dump.
        if let Some(ms) = std::env::var("FELIS_STARTUP_EXIT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            let events = self.events.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(ms));
                // RSS is process-wide, so the timer thread's sample is as
                // valid as the loop's, and reliable unlike the exit below.
                mem::log_rss("before-exit");
                // Graceful exit first so `dhat-heap` flushes its JSON. macOS
                // only pumps `EventLoopProxy` user events when the app is
                // frontmost, so force-exit as a backstop after a grace.
                events.send(AppEvent::StartupExit);
                std::thread::sleep(Duration::from_secs(2));
                std::process::exit(0);
            });
        }
        // Per implementation.md "winit", this single switch turns on
        // zwp_text_input_v3, XIM, AppKit, and TSF composition.
        window.set_ime_allowed(true);
        self.window = Some(window);
        self.renderer = Some(renderer);
        self.surface = Some(surface);
        // A fresh window starts on the platform default arrow, so the
        // remembered icon would suppress the first `set_cursor` that
        // matches it.
        self.cursor_icon = None;
        self.reflow(size);
        // Otherwise the first composition sits at a stale platform default.
        self.update_ime_cursor_area();
        // A DECSET 2031 program needs the scheme before its first DSR 996.
        self.report_color_scheme();
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        self.a11y.process_event(&event);
        match event {
            WindowEvent::CloseRequested => self.request_detach("window close requested"),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                // Re-rasterize at the new physical-px size so glyphs stay
                // crisp and the next `pixel_w/pixel_h` matches the display.
                self.scale_factor = scale_factor;
                let physical = self.font_size_physical_px();
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.reload_font_size(physical);
                }
                self.reflow_to_window(true);
                self.redraw.request();
                info!(scale_factor, "DPR changed; font rebuilt");
            }
            WindowEvent::Resized(size) => {
                if let Some(surface) = self.surface.as_mut() {
                    surface.resize(size.width, size.height);
                }
                // wgpu reconfigures the CAMetalLayer on resize and AppKit
                // rebuilds the root backing layer on layout, both dropping
                // the corner radius. See `macos_window`.
                if self.transparent
                    && let Some(window) = self.window.as_ref()
                {
                    window.repair_translucent_chrome();
                }
                self.after_metric_change(size);
            }
            WindowEvent::Occluded(false) => self.clocks.present.wake(Instant::now()),
            // A cycle in flight is a screen state the daemon has not
            // finished describing, so no redraw source paints it: a
            // blink or an animation frame landing between a `Scrolled`
            // and its rows would put the shifted grid on screen without
            // the content that follows it.
            WindowEvent::RedrawRequested
                if may_paint_grid(
                    self.renderer.is_some(),
                    self.shadow.is_rehydrating(),
                    self.pull.cycle_open(),
                ) =>
            {
                self.on_redraw(event_loop);
            }
            other => {
                if let Some(input) = self.window_input(other) {
                    self.on_window_input(input);
                }
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: AppEvent) {
        self.on_app_event(event);
        if self.exit_requested {
            event_loop.exit();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if self.a11y.tick(now) {
            self.redraw.request();
        }
        let grid = self.shadow.screen();
        let cursor = grid.cursor();
        let on_screen =
            self.shadow.viewport() == 0 && cursor.row < grid.rows() && cursor.col < grid.cols();
        // With no shader the trail clock would arm wake-ups for an
        // animation no pass draws.
        let post = self
            .renderer
            .as_ref()
            .filter(|renderer| renderer.has_post_shader())
            .zip(self.surface.as_ref())
            .map(|(renderer, surface)| {
                let (width, height) = surface.size();
                let metrics = renderer.cell_metrics();
                TrailMetrics {
                    viewport_px: [width as f32, height as f32],
                    cell_px: [metrics.width as f32, metrics.height as f32],
                }
            });
        let input = WakeInput {
            now,
            focused: self.window_focused,
            reconnecting: self.reconnecting,
            cursor: CursorFacts {
                visible: cursor.visible,
                on_screen,
                program_blink: grid.cursor_blink(),
            },
            post,
            other_deadline: self.a11y.announcement_deadline(),
        };
        let (renderer, surface) = (self.renderer.as_ref(), self.surface.as_ref());
        let wake = self.clocks.wake(&input, || {
            let (Some(renderer), Some(surface)) = (renderer, surface) else {
                return [0.0; 4];
            };
            renderer.cursor_rect_uv(grid, cursor.row, cursor.col, surface.size())
        });
        if let Some(renderer) = self.renderer.as_mut() {
            if let Some(visible) = wake.blink_visible {
                renderer.set_cursor_blink_visible(visible);
            }
            if let Some(trail) = wake.trail {
                renderer.set_trail_state(TrailState {
                    cursor_rect: trail.cursor_rect,
                    prev_cursor_rect: trail.prev_cursor_rect,
                    corners_x: trail.corners_x,
                    corners_y: trail.corners_y,
                    seconds_since_change: trail.seconds_since_change,
                });
            }
        }
        if wake.redraw {
            self.redraw.request();
        }
        if wake.turn == RedrawTurn::Retry {
            self.redraw.request();
        }
        // winit also coalesces per vsync, but one site keeps the request vs
        // flush counters observable and stops a new event source
        // sidestepping the coalescer.
        if wake.turn != RedrawTurn::Hold
            && self.redraw.flush()
            && let Some(window) = self.window.as_ref()
        {
            window.request_redraw();
            // `--trace-perf` users see how many events one paint collapsed.
            let stats = self.redraw.stats();
            tracing::trace!(
                target: "felis::redraw",
                requested = stats.requested,
                flushed = stats.flushed,
                "redraw flush",
            );
        }
        // The next-frame pull is NOT re-armed here: `about_to_wait` runs
        // once per inbound frame during a burst, far faster than vsync, so
        // pacing would become a tight request→reply loop that floods the
        // daemon with pulls (starving the PTY drain). It re-arms in
        // `RedrawRequested`, once per painted frame.

        // A steady or hidden cursor leaves `ControlFlow::Wait` untouched so
        // an idle window burns no CPU; the loop wakes at whichever clock is
        // due first.
        let deadline = wake.deadline;
        match deadline {
            Some(deadline) => event_loop.set_control_flow(ControlFlow::WaitUntil(deadline)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.outgoing.take();
        self.renderer.take();
        self.surface.take();
        self.window.take();
    }
}

impl App {
    /// Every input `window_event` hands `App`, minus winit, so a test
    /// can drive it.
    pub(crate) fn on_window_input(&mut self, input: WindowInput) {
        match input {
            WindowInput::Modifiers(mods) => {
                self.modifiers = mods;
                // Re-evaluate Ctrl+hover now, not on the next CursorMoved.
                self.update_mouse_cursor_icon();
            }
            WindowInput::ColorScheme { dark } => {
                // felis's own colors are config/OSC-driven and unaffected.
                self.send_input(&InputMsg::ColorScheme { dark });
            }
            WindowInput::Focused(focused) => {
                self.send_input(&InputMsg::FocusChange { focused });
                self.window_focused = focused;
                // A reply must not speak after the user switched away.
                if !focused {
                    self.a11y.drop_pending_announcements();
                }
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.set_window_focused(focused, Instant::now());
                }
                // Solid-on so a re-focused window shows the caret at once.
                if focused {
                    self.restart_blink();
                }
                self.fire_shader_event(if focused {
                    &ShaderEvent::FocusIn
                } else {
                    &ShaderEvent::FocusOut
                });
                // Release events while another app has focus never reach
                // us, leaving modifiers stuck.
                if !focused {
                    self.modifiers = Modifiers::empty();
                    self.key_presses.clear();
                    self.held_modifiers.clear();
                    self.update_mouse_cursor_icon();
                }
                self.redraw.request();
            }
            WindowInput::PointerLeft => {
                // A re-entry's first CursorMoved must count as "new cell".
                self.cursor_cell = None;
                self.cursor_px = None;
                self.pointer_px = None;
                self.update_post_mouse_state();
                self.update_mouse_cursor_icon();
            }
            WindowInput::PointerMoved(position) => {
                // Before the cell test returns early: sub-cell motion still
                // moves a pointer-reactive shader.
                self.pointer_px = Some(position);
                self.update_post_mouse_state();
                let Some(cell) = self.position_to_cell(position) else {
                    return;
                };
                // Even within the same cell, so a button / wheel event
                // reports fresh sub-cell pixels under `?1016`.
                self.cursor_px = self.position_to_pixel(position);
                if self.cursor_cell == Some(cell) {
                    return;
                }
                self.cursor_cell = Some(cell);
                self.update_mouse_cursor_icon();
                // A selection drag stops before the mouse-to-PTY path so the
                // program doesn't also see it.
                let drag_button_held = self.held_buttons.is_held(MouseButton::Left)
                    || self.held_buttons.is_held(MouseButton::Right);
                if drag_button_held && let DragState::Selected(sel) = &mut self.drag {
                    sel.extend(cell);
                    self.update_renderer_selection();
                    return;
                }
                // CursorMoved only reaches here once the cursor crossed into
                // a new cell, so this is a genuine drag, not the click.
                if self.held_buttons.is_held(MouseButton::Left)
                    && let DragState::Pending(anchor, mode) = self.drag
                {
                    let mut sel = match mode {
                        SelectionMode::Linear => Selection::new(anchor),
                        SelectionMode::Rectangle => Selection::new_rectangle(anchor),
                    };
                    sel.extend(cell);
                    self.drag = DragState::Selected(sel);
                    self.update_renderer_selection();
                    return;
                }
                let action = if self.held_buttons.is_empty() {
                    MouseAction::Motion
                } else {
                    MouseAction::Drag
                };
                let button = self.held_buttons.last();
                self.emit_mouse(button, action, cell);
            }
            WindowInput::Button { pressed, button } => self.on_mouse_input(pressed, button),
            WindowInput::Wheel(delta) => self.on_wheel(delta),
            WindowInput::Key(press) => self.on_key(&press),
            WindowInput::Ime(ime) => {
                // The commit string is finalized UTF-8; the encoder's
                // modifier / disambiguation logic doesn't apply, so the bytes
                // ferry raw (like a paste). Pre-edit text routes to the
                // renderer overlay.
                self.apply_ime_event(&ime);
                if let Some(bytes) = ime_commit_bytes(&ime) {
                    self.ferry_key_bytes(bytes);
                }
            }
            WindowInput::DroppedFile(path) => {
                // Not OSC 72 (docs/explanation/input.md "Drag-and-drop"); no shell-aware
                // quoting (principle 4). Routed through the paste path so bracketed-paste
                // guards apply. Trailing space separates successive file drops.
                let mut bytes = dropped_path_bytes(&path);
                bytes.push(b' ');
                tracing::debug!(target: "felis::input", ?path, "file dropped");
                self.ferry_paste(&bytes);
            }
        }
    }

    fn on_key(&mut self, press: &KeyPress) {
        let is_press = press.is_press();
        let key = &press.key;
        let text = press.text.as_deref();
        // A notice reports the previous keypress, so it dies with
        // this one: cleared before dispatch, since the handlers
        // below may raise a new one for the key being pressed.
        if is_press {
            self.clear_notice();
        }
        // Keymap dispatch (docs/explanation/input.md): a hit consumes
        // the keypress, a miss falls through to the input encoder.
        // An open confirmation bar owns the keyboard outright,
        // chords included, so re-pressing `kill_session` or a paste
        // chord can't stack a second question under the first.
        if is_press && self.handle_confirm_key(key, text) {
            return;
        }
        if is_press && self.dispatch_chord(key, press.mods) {
            return;
        }
        // Before the input encoder so the keys hit the search bar,
        // not the program (REQ-607).
        if is_press
            && self.search.mode == SearchUiMode::Composing
            && self.handle_search_compose_key(key, text)
        {
            return;
        }
        // Esc dismisses, `n` / `N` navigate; before the encoder so
        // they don't leak to the program.
        if is_press
            && self.search.mode == SearchUiMode::Active
            && self.handle_search_active_key(key, text)
        {
            return;
        }
        self.ferry_key(press.to_wire());
    }

    /// `None` drops the event (see `option_compose::KeyPresses::resolve`).
    fn key_press(&mut self, event: &KeyEvent) -> Option<KeyPress> {
        let kind = input::event_kind(event.state, event.repeat);
        let mods = self.held_modifiers.track(
            event.physical_key,
            &input::pressed_key(&event.logical_key, event.physical_key),
            kind,
            self.modifiers,
        );
        let stroke = self.key_presses.resolve(
            event.physical_key,
            kind,
            &event.logical_key,
            event.text.as_deref(),
            option_compose::text_with_all_modifiers(event),
            mods,
        )?;
        let character = matches!(stroke.key, winit::keyboard::Key::Character(_));
        Some(KeyPress {
            key: input::pressed_key(&stroke.key, event.physical_key),
            unshifted: input::unshifted(
                &input::key_without_modifiers(event),
                stroke.mods,
                stroke.composed,
                &self.held_modifiers,
            )
            .filter(|_| character),
            base_layout: winit_keys::base_layout(event.physical_key).filter(|_| character),
            text: stroke.text,
            mods: stroke.mods,
            kind,
            location: input::location(event.location),
        })
    }

    /// `None` for an event that is not input, or a button no encoding
    /// can name.
    fn window_input(&mut self, event: WindowEvent) -> Option<WindowInput> {
        Some(match event {
            WindowEvent::ModifiersChanged(state) => {
                WindowInput::Modifiers(winit_keys::mods(state.state()))
            }
            WindowEvent::ThemeChanged(theme) => WindowInput::ColorScheme {
                dark: theme == winit::window::Theme::Dark,
            },
            WindowEvent::Focused(focused) => WindowInput::Focused(focused),
            WindowEvent::CursorLeft { .. } => WindowInput::PointerLeft,
            WindowEvent::CursorMoved { position, .. } => WindowInput::PointerMoved(position),
            WindowEvent::MouseInput { state, button, .. } => WindowInput::Button {
                pressed: state == ElementState::Pressed,
                button: map_button(button)?,
            },
            WindowEvent::MouseWheel { delta, .. } => WindowInput::Wheel(match delta {
                MouseScrollDelta::LineDelta(x, y) => WheelDelta::Lines(x, y),
                MouseScrollDelta::PixelDelta(p) => WheelDelta::Pixels(p.x, p.y),
            }),
            WindowEvent::KeyboardInput { event, .. } => WindowInput::Key(self.key_press(&event)?),
            WindowEvent::Ime(ime) => WindowInput::Ime(match ime {
                Ime::Enabled => ImeInput::Enabled,
                Ime::Preedit(text, cursor) => ImeInput::Preedit(text, cursor),
                Ime::Commit(text) => ImeInput::Commit(text),
                Ime::Disabled => ImeInput::Disabled,
            }),
            WindowEvent::DroppedFile(path) => WindowInput::DroppedFile(path),
            _ => return None,
        })
    }

    /// The whole of `user_event`, minus the loop, so a test can drive it.
    pub(crate) fn on_app_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::Accessibility(event) => self.on_accessibility(&event),
            AppEvent::GridFrame { msg, conn_gen } => {
                if conn_gen != self.conn_gen {
                    // Applying it would paint the previous session's content
                    // into the new session's shadow.
                    tracing::debug!(conn_gen, live = self.conn_gen, "stale grid frame; dropping");
                    return;
                }
                // `grid_change_invalidates_selection` needs the alt-screen
                // flag and the viewport on both sides of the apply.
                let alt_screen_before = self.shadow.alt_screen();
                let viewport_before = (self.shadow.viewport(), self.shadow.viewport_anchor());
                if let Err(err) = self.shadow.apply(&msg) {
                    // A value the frame layer cannot catch: `packed_cells`
                    // is opaque `bytes` to the envelope, and a coordinate
                    // is legal in its own field. Applying it would paint a
                    // screen the daemon never composed.
                    warn!(?err, "grid frame refused; closing the connection");
                    self.close_daemon_connection(conn_gen);
                    return;
                }
                if self.shadow.take_title_dirty().is_some() {
                    self.refresh_window_title();
                }
                // A frame that moved cells or the link table can change
                // what is under a stationary pointer; the preview and
                // Ctrl+Click must agree on the same target, so this can't
                // wait for the next CursorMoved.
                if grid_msg_moves_hover_target(&msg) {
                    self.update_mouse_cursor_icon();
                }
                if let Some(write) = self.shadow.take_pending_clipboard_set() {
                    // Routed by the target bitmap the producer named (`c` /
                    // `p`); both program paths are hostile-gated in the
                    // backend. The program already issued the OSC, so
                    // retrying an unavailable backend is up to it.
                    let to_clipboard = write
                        .selection
                        .contains(felis_client_core::protocol::ClipboardSelection::CLIPBOARD);
                    if to_clipboard && let Err(err) = self.clipboard.write(&write.data) {
                        warn!(?err, selection = ?write.selection, "clipboard write");
                    }
                    if write
                        .selection
                        .contains(felis_client_core::protocol::ClipboardSelection::PRIMARY)
                        && let Err(err) = self.clipboard.write_primary_program(&write.data)
                    {
                        warn!(?err, selection = ?write.selection, "primary clipboard write");
                    }
                    if to_clipboard {
                        self.last_osc_52_write = Some(write.data);
                    }
                }
                if let Some(effect) = renderer_effect(&msg)
                    && let Some(renderer) = self.renderer.as_mut()
                {
                    apply_renderer_effect(renderer, effect);
                }
                match &msg {
                    GridMsg::CursorState { .. } => {
                        self.update_ime_cursor_area();
                        // Blink restarts on activity (kitty / xterm).
                        self.restart_blink();
                    }
                    // A notification (docs/reference/protocols/notifications.md)
                    // flashes the same way BEL does: felis never draws a
                    // popup, and the content went to observer connections.
                    GridMsg::Attention { source } => {
                        if let Some(window) = self.window.as_ref() {
                            window.request_attention();
                        }
                        if *source == AttentionSource::Bell {
                            self.fire_shader_event(&ShaderEvent::Bell);
                        }
                    }
                    GridMsg::CommandOutput { text, omitted } => {
                        if self.window_focused
                            && let Some(text) =
                                felis_client_core::a11y_text::announcement_text(text, *omitted)
                        {
                            self.a11y.announce(text, Instant::now());
                        }
                    }
                    _ => {}
                }
                // See `grid_change_invalidates_selection`.
                if matches!(self.drag, DragState::Selected(_))
                    && grid_change_invalidates_selection(
                        &msg,
                        alt_screen_before,
                        self.shadow.alt_screen(),
                        viewport_before,
                    )
                {
                    self.drag = DragState::Idle;
                    self.update_renderer_selection();
                }
                // A compose-cycle frame answers the outstanding pull (facet
                // pushes ship outside the gate, `pull::answers_pull`).
                self.pull.on_frame(&msg);
                self.a11y.mark_changed();
                self.redraw.request();
            }
            AppEvent::SearchFrame { msg, conn_gen } => {
                if conn_gen != self.conn_gen {
                    tracing::debug!(
                        conn_gen,
                        live = self.conn_gen,
                        "stale search frame; dropping"
                    );
                    return;
                }
                // Mode-gated so a stale frame after Esc doesn't churn the bar.
                if self.search.mode != SearchUiMode::Active {
                    return;
                }
                let SearchToClientMsg::Match {
                    line_index,
                    col_spans,
                    anchor,
                    ..
                } = msg;
                self.search.matches.push(SearchHitRecord {
                    line_index,
                    col_spans,
                    anchor,
                });
                self.redraw.request();
            }
            AppEvent::SearchEnded {
                stream_id,
                outcome,
                conn_gen,
            } => {
                if conn_gen != self.conn_gen {
                    tracing::debug!(conn_gen, live = self.conn_gen, "stale search terminal");
                    return;
                }
                // A terminal for a stream this bar has moved on from must not
                // revive the bar or overwrite the newer search's state.
                if self.search.stream != Some(stream_id) {
                    tracing::debug!(%stream_id, "terminal for a superseded search stream");
                    return;
                }
                self.search.stream = None;
                self.search.streaming = false;
                match outcome {
                    Err(err) => {
                        warn!(error = %err, "search error from daemon");
                        self.search.error = Some(err);
                    }
                    Ok(_count) => {
                        if !self.search.matches.is_empty() && self.search.current.is_none() {
                            // Auto-jump to the youngest hit, as kitty / less
                            // do on `/foo<Enter>`.
                            self.advance_search_hit(SearchDirection::Older);
                        }
                    }
                }
                self.redraw.request();
            }
            AppEvent::ImageFrame { msg, conn_gen } => {
                if conn_gen != self.conn_gen {
                    // Image ids are session-scoped: a late frame would
                    // allocate against ids the new session reuses.
                    tracing::debug!(
                        conn_gen,
                        live = self.conn_gen,
                        "stale image frame; dropping"
                    );
                    return;
                }
                // Chunks and frame or region headers only build up a pixel buffer;
                // redrawing per chunk would turn one multi-MiB transmission
                // into N full frame encodes. A new-image header does
                // repaint, since a same-id replacement hides the image from
                // its start. ShowFrame is the animation tick.
                let needs_redraw = !matches!(
                    msg,
                    ImageMsg::Chunk { .. }
                        | ImageMsg::Header {
                            target: felis_client_core::protocol::ImageTarget::Frame { .. }
                                | felis_client_core::protocol::ImageTarget::Region { .. },
                            ..
                        }
                );
                // Producer-reported geometry, so a real-device session can
                // verify yazi/mdcat pre-scale as expected.
                match &msg {
                    ImageMsg::Header {
                        id,
                        target: felis_client_core::protocol::ImageTarget::New { width, height, .. },
                    } => {
                        info!(image_id = id.0, width, height, "image header");
                    }
                    ImageMsg::Placement {
                        image_id,
                        placement_id,
                        cols,
                        rows,
                        ..
                    } => {
                        info!(
                            image_id = image_id.0,
                            placement_id = ?placement_id,
                            cols,
                            rows,
                            "image placement"
                        );
                    }
                    _ => {}
                }
                if let Err(err) = self.image_shadow.apply(&msg) {
                    // A header claiming memory the protocol does not
                    // allow: the same answer a row that did not decode
                    // gets (A-7), since a peer that orders one
                    // allocation it is not entitled to has already
                    // stopped being the authority the mirror trusts.
                    warn!(?err, "image claim refused; closing the connection");
                    self.close_daemon_connection(conn_gen);
                    return;
                }
                if needs_redraw {
                    self.redraw.request();
                }
            }
            AppEvent::DaemonClosed { conn_gen } => self.on_daemon_closed(conn_gen),
            AppEvent::Detached => {
                info!("detached from session; exiting (session survives)");
                self.exit_requested = true;
            }
            AppEvent::StartupExit => {
                // Unwind the loop cleanly so a `dhat-heap` build flushes its
                // JSON; only reached when macOS pumps the user event, else
                // the timer thread's force-exit backstop fires.
                info!("FELIS_STARTUP_EXIT_MS elapsed; exiting after startup measurement");
                self.exit_requested = true;
            }
            AppEvent::ConfigReloaded => {
                self.reload_config();
            }
            AppEvent::SessionSwitchReady {
                link,
                attach,
                pull_enabled,
                record,
                retargeted,
            } => {
                if crate::exit_ladder::pushes_trail(
                    record,
                    self.on_transient,
                    self.switch_state.session_gone(),
                ) {
                    self.trail.push(self.current_place());
                }
                if let Some(new_reconnector) = retargeted {
                    self.reconnector = new_reconnector;
                }
                self.on_transient = crate::exit_ladder::transient_after(record, self.on_transient);
                self.install_new_session(*link, &attach, pull_enabled);
                if std::mem::take(&mut self.reconnecting) {
                    info!("reconnected to the session this window was on");
                    self.refresh_window_title();
                }
                self.run_pending_push();
                // After the push: a continuation it started is what says
                // the unwind has not settled, and only then is the
                // handoff not this landing's to drop.
                self.settle_handoff(crate::exit_ladder::carries_handoff(record));
            }
            AppEvent::ReconnectFailed { reason, detail } => {
                self.switch_state = SwitchState::Idle;
                self.reconnecting = false;
                let Some(reason) = reason else {
                    // The carrier dropped before `SessionExited` could
                    // arrive and the re-dial learned the verdict instead;
                    // the window owes the user the same unwind either way.
                    warn!(%detail, "the reconnect found the session gone; taking the exit ladder");
                    self.trail.prune(&self.current_place());
                    if self.begin_exit_ladder("the reconnect found the session gone") {
                        self.exit_requested = true;
                    }
                    return;
                };
                error!(%detail, remedy = reason.remedy(), "{}", reason.headline());
                // Read after the loop unwinds; the window closes either
                // way, so the status is all that is left to say it with.
                self.terminal_exit = Some(reason);
                self.exit_requested = true;
            }
            AppEvent::SessionSwitchFailed {
                reason,
                target_vanished,
            } => {
                let (session_gone, retry) = match self.switch_state {
                    SwitchState::InFlight {
                        session_gone,
                        retry,
                    } => (session_gone, retry),
                    SwitchState::Idle => (false, None),
                };
                self.switch_state = SwitchState::Idle;
                if target_vanished && let Some(direction) = retry {
                    // The roster the pick came from is provably stale, so
                    // B-11 spends one refetch, and exactly one: a second
                    // failure takes the branches below.
                    info!(reason, "switch target went away; re-picking once");
                    self.retry_switch(direction);
                } else if session_gone {
                    // Also where a landing that carried the exit starts
                    // the ladder: its deadline runs from here, not from
                    // an exit the landing may have outlived.
                    warn!(reason, "the session is gone and the landing failed");
                    if self.begin_exit_ladder("the landing failed") {
                        self.exit_requested = true;
                    }
                } else {
                    match std::mem::replace(&mut self.pipe_state, PipeState::Idle) {
                        PipeState::Active { region, .. } => {
                            warn!(reason, "pipe switch-in failed; staying on current session");
                            drop(region);
                        }
                        PipeState::Awaiting { .. } => {
                            warn!(reason, "pipe switch-in failed; staying on current session");
                        }
                        parked @ PipeState::Returning { .. } => {
                            warn!(reason, "session switch failed; staying on current session");
                            self.pipe_state = parked;
                        }
                        PipeState::Idle => {
                            warn!(reason, "session switch failed; staying on current session");
                        }
                    }
                }
                // A close or a queue overflow under the landing was
                // absorbed as `AwaitSwitch`. Staying on that connection
                // would put the window back on a carrier it cannot
                // speak over, so the outcome is decided here instead,
                // with the switch out of the way.
                if self.outgoing.as_ref().is_some_and(Outbox::is_lost) {
                    warn!("the connection behind the failed switch is gone; closing it");
                    self.on_daemon_closed(self.conn_gen);
                }
                self.run_pending_push();
                // A failed continuation is still a continuation ending:
                // whatever it left parked is settled here unless the
                // push it just ran started another.
                self.settle_handoff(false);
            }
            AppEvent::PipeRegionReady { data, position } => {
                // The sink is not echoed in the reply.
                let Some((target, viewport)) = self.pipe_state.take_awaiting() else {
                    tracing::debug!("unsolicited pipe region data; ignoring");
                    return;
                };
                if data.is_empty() {
                    // An unresolvable region (no OSC 133 range yet) and an
                    // empty one answer alike. The handoff is over either
                    // way, so a parked push runs now.
                    tracing::debug!("pipe: empty region; ignoring");
                    self.run_pending_push();
                    return;
                }
                self.finish_pipe(&data, position, target, viewport);
            }
            AppEvent::RosterListed {
                request,
                sessions,
                conn_gen,
            } => {
                if conn_gen != self.conn_gen {
                    // The swap already dropped the fetch that asked for it.
                    tracing::debug!(conn_gen, live = self.conn_gen, "stale session roster");
                    return;
                }
                self.apply_roster(request, &sessions);
            }
            AppEvent::RosterFetchTimedOut { request, conn_gen } => {
                // The timer always fires, including for fetches that
                // resolved long ago.
                if conn_gen != self.conn_gen || !self.pending_switch.awaiting(request) {
                    return;
                }
                warn!("the daemon did not answer the session roster query in time");
                self.abandon_fetch();
            }
            AppEvent::RequestRefused {
                request,
                detail,
                conn_gen,
            } => {
                if conn_gen != self.conn_gen {
                    tracing::debug!(conn_gen, live = self.conn_gen, "stale request refusal");
                    return;
                }
                if self.pending_switch.awaiting(request) {
                    // The pending-switch slot gates every later chord, so a
                    // refusal nobody cleared would leave the window unable
                    // to switch for the rest of the connection.
                    warn!(%detail, "daemon refused the session roster query");
                    self.abandon_fetch();
                    return;
                }
                warn!(%detail, "daemon refused the pipe region request");
                // `is_busy` gates the chord, so a sink nobody released would
                // make the window unable to pipe again.
                drop(self.pipe_state.take_awaiting());
                self.run_pending_push();
            }
            AppEvent::ReattachRequested { reconnector, id } => {
                let pending = crate::PendingReattach { reconnector, id };
                // The daemon declines to push a same-session switch, so this
                // is a push whose target the window reached while it was in
                // flight; re-attaching would rehydrate onto the same grid.
                if pending.place() == self.current_place() {
                    info!("reattach push targets the current session; ignoring");
                } else if self.is_busy() {
                    // The daemon already counted this push as delivered (the
                    // CLI exited 0); park it for when the transition lands.
                    info!(id = %SessionHex(id), "client busy; deferring reattach push");
                    self.pending_reattach = Some(pending);
                    self.pending_retarget = None;
                } else {
                    self.reattach_now(pending);
                }
            }
            AppEvent::RetargetRequested { target } => {
                // Same deferral contract as a reattach push. No same-id
                // short-circuit: the target lives on another daemon, so
                // "same id" is meaningless across the namespace boundary.
                if self.is_busy() {
                    info!("client busy; deferring retarget push");
                    self.pending_retarget = Some(target);
                    self.pending_reattach = None;
                } else {
                    self.retarget(target);
                }
            }
            AppEvent::SessionExited { conn_gen, place } => {
                self.trail.prune(&place);
                // A deliberate reattach the user made before this event
                // was handled stays on the corpse it named, as the plain
                // attach promises; only the live connection's own exit
                // moves the window.
                if conn_gen != self.conn_gen {
                    info!(
                        id = %SessionHex(place.session_id),
                        "SessionExited from a superseded connection; pruned the trail only"
                    );
                } else if self.switch_state.carry_exit() {
                    // Ahead of the transient branch: a pipe/run switch-in
                    // marks `Active` before its create lands, so starting
                    // the ladder here would run a second dial beside a
                    // create still in flight and unlink its region under it.
                    info!("shell exited during a switch; the in-flight landing carries the exit");
                } else if let PipeState::Active { viewport, .. } = self.pipe_state {
                    info!("run/pipe transient exited; returning to originating session");
                    self.park_pipe_return(viewport);
                    if self.begin_exit_ladder("the pipe/run transient exited") {
                        self.exit_requested = true;
                    }
                } else {
                    // A chord's fetch on the wire rides the connection this
                    // exit is tearing down; the ladder's own dial picks.
                    if self.pending_switch.is_fetching() {
                        info!("shell exited under a pending switch chord; the exit supersedes it");
                    }
                    self.pending_switch.cancel();
                    // The pump applied every queued row before handing this
                    // event over, so the shadow already holds the shell's
                    // last screen; ask for the frame in case one is still
                    // presented before the window goes.
                    self.redraw.request();
                    if self.begin_exit_ladder("shell exited") {
                        self.exit_requested = true;
                    }
                }
            }
        }
    }

    /// Whether the daemon closed it or this window did.
    fn on_daemon_closed(&mut self, conn_gen: u64) {
        let outcome = daemon_closed_outcome(
            conn_gen,
            self.conn_gen,
            self.switch_state.in_flight(),
            &self.pipe_state,
        );
        match outcome {
            ClosedOutcome::Ignore => {
                tracing::debug!(
                    conn_gen,
                    live = self.conn_gen,
                    "superseded connection closed; ignoring"
                );
            }
            ClosedOutcome::AwaitSwitch => {
                info!("daemon connection closed during a switch; awaiting the switch outcome");
                if let Some(outgoing) = self.outgoing.as_ref() {
                    outgoing.mark_lost();
                }
            }
            ClosedOutcome::PipeReturn { viewport } => {
                // The same ladder the typed exit takes, so no return
                // path sits outside the ladder's bound.
                info!("pipe command exited; returning to originating session");
                self.park_pipe_return(viewport);
                if self.begin_exit_ladder("the pipe/run transient's channel closed") {
                    self.exit_requested = true;
                }
            }
            ClosedOutcome::Reconnect => self.begin_reconnect(),
        }
    }

    /// `abort` is best-effort, so the generation bump inside
    /// `install_new_session` remains what holds the line on reconnect.
    fn close_daemon_connection(&mut self, conn_gen: u64) {
        if let Some(pump) = self.pump.as_ref() {
            pump.abort_reader();
        }
        self.on_daemon_closed(conn_gen);
    }

    fn on_mouse_input(&mut self, pressed: bool, button: MouseButton) {
        if pressed && button == MouseButton::Left {
            self.last_press_px = self.pointer_px;
            self.fire_shader_event(&ShaderEvent::LeftPress);
        }
        self.update_post_mouse_state();
        let Some(cell) = self.cursor_cell else { return };
        // Ctrl+Left on an armed OSC 8 cell opens the URL without program forwarding.
        // Recomputed here rather than read from `hover_target` so the press acts on
        // the cell it landed in rather than the last hovered cell.
        if pressed
            && button == MouseButton::Left
            && let Some(target) = activation_target(
                &self.shadow,
                Some(cell),
                self.modifiers,
                self.link_preview_row_free(),
            )
            // What the last painted frame actually showed, not what the
            // state says it would show: the bottom row can change owner
            // with no pointer or modifier event behind it, and a press
            // arriving before the freed row has been repainted would open
            // a target no frame ever previewed.
            && activation_matches_preview(self.presented_link_target.as_ref(), &target)
        {
            if let Err(err) = open_url(&target) {
                // No launcher started, so no other window takes focus:
                // leave `self.modifiers` alone.
                warn!(?err, "open URL failed");
            } else {
                let (scheme, len) = target.log_fields();
                info!(?scheme, len, "opened OSC 8 hyperlink");
                // Clear Ctrl because the launched browser steals focus before release events
                // arrive, which would otherwise leave the Pointer icon stuck. Confined to
                // successful launches so modifiers stay consistent on failure.
                self.modifiers.remove(Modifiers::CONTROL);
                self.update_mouse_cursor_icon();
            }
            return;
        }
        // A release takes the path its own press took; the mouse-mode /
        // Shift predicate can flip while the button is down.
        if !pressed {
            match self.held_buttons.release(button) {
                Some(PressRouting::Grabbed) => {
                    // A click that never dragged leaves a stranded anchor.
                    if matches!(self.drag, DragState::Pending(..)) {
                        self.drag = DragState::Idle;
                    }
                    // Linux PRIMARY auto-copy; nothing selected after a
                    // no-drag click or a mid-hold grid invalidation.
                    if self.selection().is_some() {
                        self.auto_copy_selection_to_primary();
                    }
                }
                Some(PressRouting::Forwarded) => {
                    self.emit_mouse(Some(button), MouseAction::Release, cell);
                }
                // The client swallowed the press whole, or it landed before
                // this window had the pointer; the program saw no press.
                None => {}
            }
            return;
        }
        // Shift overrides program-side capture (xterm convention).
        let mouse_mode_active = self.shadow.mouse_protocol_active();
        let shift_held = self.modifiers.shift_key();
        if button == MouseButton::Left && should_start_selection(mouse_mode_active, shift_held) {
            self.drag = if self.modifiers.alt_key() {
                // Alt+press anchors a rectangle (macOS Option+drag; right-drag
                // is the xterm sibling below). A "rectangle word" has no
                // meaning, so the streak resets.
                self.click_streak.reset();
                DragState::Pending(cell, SelectionMode::Rectangle)
            } else {
                let streak = self.click_streak.record(Instant::now(), cell);
                let grid = self.shadow.screen();
                match streak {
                    2 => DragState::Selected(
                        Selection::word_at(grid, cell).unwrap_or_else(|| Selection::new(cell)),
                    ),
                    3 => DragState::Selected(
                        Selection::line_at(grid, cell.row).unwrap_or_else(|| Selection::new(cell)),
                    ),
                    // A click with no drag leaves nothing highlighted: the
                    // user clicked to dismiss, not to select.
                    _ => DragState::Pending(cell, SelectionMode::Linear),
                }
            };
            self.update_renderer_selection();
            self.held_buttons
                .press(MouseButton::Left, PressRouting::Grabbed);
            return;
        }
        // Forwarded to the program: no multi-click selection is being built.
        if button == MouseButton::Left {
            self.click_streak.reset();
        }
        // Right+Press starts a rectangle selection (xterm convention).
        if button == MouseButton::Right && should_start_selection(mouse_mode_active, shift_held) {
            self.drag = DragState::Selected(Selection::new_rectangle(cell));
            self.update_renderer_selection();
            self.held_buttons
                .press(MouseButton::Right, PressRouting::Grabbed);
            return;
        }
        // Middle-click pastes PRIMARY (xterm / urxvt / alacritty / kitty),
        // Shift overriding mouse mode. Selection stays untouched: xterm
        // defines paste as independent of selection state.
        if button == MouseButton::Middle && (!mouse_mode_active || shift_held) {
            self.paste_from_primary();
            return;
        }
        // See `forwarded_press_dismisses_selection` for why Middle is
        // excluded.
        if forwarded_press_dismisses_selection(button)
            && matches!(self.drag, DragState::Selected(_))
        {
            self.drag = DragState::Idle;
            self.update_renderer_selection();
        }
        self.held_buttons.press(button, PressRouting::Forwarded);
        self.emit_mouse(Some(button), MouseAction::Press, cell);
    }

    fn on_wheel(&mut self, delta: WheelDelta) {
        let Some(cell) = self.cursor_cell else { return };
        // macOS delivers inertia as ordinary MouseWheel events and winit
        // 0.30 cannot flag them (`wheel_starts_new_stream`), so without
        // the latch a Ctrl press landing during leftover inertia would
        // turn an in-flight scroll into a font zoom.
        let now = Instant::now();
        let gap = self.last_wheel_at.map(|t| now.saturating_duration_since(t));
        self.last_wheel_at = Some(now);
        if wheel_starts_new_stream(gap) {
            self.wheel_zoom_latched = self.modifiers.control_key();
        }
        // Ctrl+wheel zoom (kitty, alacritty, browsers) preempts the program
        // even on alt-screen + mouse-mode, so a tmux user can still zoom;
        // Shift doesn't gate it. The latch keeps zoom tied to the stream's
        // opening intent.
        if self.wheel_zoom_latched && self.modifiers.control_key() {
            let dpx = wheel_zoom_delta_px(delta);
            if dpx != 0.0 {
                self.adjust_font_size(dpx);
            }
            return;
        }
        let mouse_mode_active = self.shadow.mouse_protocol_active();
        let on_alt = self.shadow.alt_screen();
        // Shift+wheel escapes a mouse-grabbing program (htop, mc,
        // vim+mouse) to page through history, as kitty / wezterm do.
        let force_scroll = self.modifiers.shift_key() && !on_alt;
        let encoding = if force_scroll {
            WheelEncoding::Scroll
        } else {
            wheel_encoding_for(mouse_mode_active, on_alt)
        };
        match encoding {
            WheelEncoding::MouseButtons => {
                for button in wheel_buttons(delta) {
                    self.emit_mouse(Some(button), MouseAction::Press, cell);
                }
            }
            WheelEncoding::ArrowKeys => {
                let bytes = wheel_arrow_bytes(delta, self.modifiers.shift_key());
                if !bytes.is_empty() {
                    self.send_input(&InputMsg::KeyBytes(bytes));
                }
            }
            WheelEncoding::Scroll => {
                // Wheel rolled up = scroll back into history.
                let shift = self.modifiers.shift_key();
                if shift {
                    // One tick = one half-page (kitty's scroll_half_page): a
                    // half-page per trackpad pixel is unusable.
                    let ticks = wheel_y_ticks(delta);
                    if ticks == 0 {
                        return;
                    }
                    let step = if ticks > 0 {
                        felis_client_core::action::ScrollStep::HalfPageUp
                    } else {
                        felis_client_core::action::ScrollStep::HalfPageDown
                    };
                    for _ in 0..ticks.unsigned_abs() {
                        self.apply_scroll(step);
                    }
                } else {
                    let cell_h = self
                        .renderer
                        .as_ref()
                        .map_or(20.0, |renderer| f64::from(renderer.cell_metrics().height));
                    let rows = wheel_pixels_to_rows(
                        delta,
                        cell_h,
                        self.scroll_multiplier,
                        &mut self.scroll_pixel_accum_y,
                    );
                    self.scroll_by_rows(rows);
                }
            }
        }
    }

    fn on_redraw(&mut self, event_loop: &ActiveEventLoop) {
        // The shadow's dirty bit fires on `ImageMsg::Complete`; the
        // renderer caches the atlas slot for later frames.
        let dirty_ids = self.image_shadow.take_dirty_images();
        self.settle_hover_target_for_frame();
        // Nothing is on screen until `render` returns; a frame that never
        // reaches the compositor must not leave a target armed.
        self.presented_link_target = None;
        let search_overlay = self.build_search_overlay();
        let confirm_overlay = self.build_confirm_overlay();
        let link_preview_overlay = self.build_link_preview_overlay();
        // The target this frame puts on screen, kept beside the overlay it
        // was built from so the click gate compares against what was
        // painted rather than against a hover read at press time.
        let painted_target = link_preview_overlay
            .as_ref()
            .and_then(|_| self.hover_target.clone());
        // Borrowed this late: the overlay builders need `&self` as a whole.
        let (Some(window), Some(renderer), Some(surface)) = (
            self.window.as_ref(),
            self.renderer.as_mut(),
            self.surface.as_mut(),
        ) else {
            return;
        };
        let metrics = renderer.cell_metrics();
        self.image_shadow.layout_into(
            &mut self.image_layout,
            self.shadow.screen(),
            (metrics.width as f32, metrics.height as f32),
            self.shadow.viewport(),
        );
        renderer.set_search_overlay(search_overlay);
        renderer.set_confirm_overlay(confirm_overlay);
        renderer.set_link_preview_overlay(link_preview_overlay);
        let outcome = renderer.render(
            &mut *surface,
            FrameInput {
                screen: self.shadow.screen(),
                dirty_images: &dirty_ids,
                // Not just the dirty batch: an atlas reset invalidates every
                // slot, and the renderer re-uploads the whole live set.
                images: &ShadowImages(&self.image_shadow),
                layout: &self.image_layout,
                viewport: self.shadow.viewport(),
                viewport_max: self.shadow.viewport_max(),
                now: Instant::now(),
            },
        );
        // Whatever the outcome: the renderer took the rows into its
        // instance buffers before acquiring the surface.
        self.shadow.clear_damage();
        let painted = outcome.is_ok();
        let was_stalled = self.clocks.present.stalled();
        if painted {
            self.redraw.painted();
            self.clocks.present.presented();
        } else {
            let interval = window.refresh_interval();
            self.clocks.present.unpresented(Instant::now(), interval);
        }
        let glyphs_incomplete = outcome.as_ref().is_ok_and(|o| o.repaint);
        if let Err(err) = outcome {
            match err {
                // Stale swapchain (compositor reconnect, mode change, DPI
                // switch): reconfigure and drop this frame; winit requests
                // another redraw.
                RenderError::Surface(SurfaceError::Lost | SurfaceError::Outdated) => {
                    surface.reconfigure();
                }
                // Not recoverable by retrying.
                RenderError::Surface(SurfaceError::OutOfMemory) => {
                    error!("surface out of memory; exiting");
                    event_loop.exit();
                }
                RenderError::Surface(SurfaceError::Timeout) if was_stalled => {
                    tracing::debug!("surface still cannot present; skipping frame");
                }
                RenderError::Surface(SurfaceError::Timeout) => {
                    warn!("surface cannot present; pausing frame pulls until it can");
                }
                other @ (RenderError::Surface(SurfaceError::Other(_)) | RenderError::Poisoned) => {
                    warn!(?other, "render failed");
                }
            }
        }
        // Cells painted blank because the glyph atlas was full; rendering
        // is damage-driven, so nothing else will dirty those rows.
        if glyphs_incomplete {
            self.redraw.request();
        }
        // A frame that ran out of atlas may have dropped glyphs from the
        // preview bar as readily as from the grid, and a target missing
        // its first characters reads as a different host. Arm only on a
        // frame that drew every glyph it was asked for.
        if painted && !glyphs_incomplete {
            self.presented_link_target = painted_target;
        }
        // Whatever the present's outcome: the tree reads the shadow, not
        // the surface, and follows exactly the screens this gate paints.
        self.flush_accessibility();
        // Demand-driven emission (docs/explanation/rendering/pipeline.md):
        // once per presented frame, which the present paces at vsync, so
        // the daemon ships at most one coalesced diff per vsync.
        if self.pull.after_frame(painted) {
            self.send_input(&InputMsg::NextGridFrame);
            tracing::trace!(
                target: "felis::pull",
                sent = self.pull.sent(),
                "grid frame pull",
            );
        }
        // Last in the frame: the run's evidence is the frame just painted.
        self.smoke_step();
    }
}

/// Whether a `RedrawRequested` may paint. The source of the request is
/// deliberately not a parameter: a blink, an animation tick, a facet
/// push and a pending redraw are all the same hazard mid-cycle, which
/// is putting a `Scrolled` on screen without the rows that follow it.
const fn may_paint_grid(has_surface: bool, rehydrating: bool, cycle_open: bool) -> bool {
    has_surface && !rehydrating && !cycle_open
}

/// On Unix the raw `OsStr`, so a non-UTF-8 filename reaches the shell
/// intact; Windows (UTF-16) has no byte-exact path, so lossy conversion
/// is the floor there.
#[cfg(unix)]
fn dropped_path_bytes(path: &std::path::Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn dropped_path_bytes(path: &std::path::Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

#[cfg(all(test, unix))]
mod drop_tests {
    use super::dropped_path_bytes;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;

    #[test]
    fn plain_utf8_path_round_trips() {
        assert_eq!(
            dropped_path_bytes(Path::new("/tmp/a b.txt")),
            b"/tmp/a b.txt"
        );
    }

    #[test]
    fn non_utf8_path_bytes_survive_unmangled() {
        // Lossy conversion would turn 0xFF into U+FFFD, breaking the file path.
        let raw = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff.bin"));
        assert_eq!(dropped_path_bytes(raw), b"/tmp/\xff.bin");
    }
}

#[cfg(test)]
mod paint_gate_tests {
    use super::may_paint_grid;
    use felis_client_core::protocol::{AttentionSource, GridMsg, ScrollDirection};
    use felis_client_core::pull::PullScheduler;

    fn painted(pull: &PullScheduler) -> bool {
        may_paint_grid(true, false, pull.cycle_open())
    }

    /// A cycle that has begun arriving paints nothing, whatever asks
    /// for the redraw, until its marker closes it.
    #[test]
    fn no_redraw_source_paints_a_cycle_before_its_marker() {
        let mut pull = PullScheduler::new(true);
        assert!(pull.after_frame(true));
        assert!(painted(&pull), "an idle window paints");

        pull.on_frame(&GridMsg::Scrolled {
            region_top: 0,
            region_bottom: 23,
            n_rows: 5,
            direction: ScrollDirection::Up,
        });
        assert!(
            !painted(&pull),
            "the scroll alone must not reach the screen"
        );

        pull.on_frame(&GridMsg::Attention {
            source: AttentionSource::Bell,
        });
        assert!(!painted(&pull), "a facet push cannot paint the grid");

        pull.on_frame(&GridMsg::CycleEnd);
        assert!(painted(&pull), "the marker releases the paint");
    }

    /// A transport that dies mid-cycle leaves the `Scrolled` it already
    /// applied on the shadow with no rows behind it. Replacing the
    /// scheduler on the reconnect must not paint that screen; only the
    /// replacement's burst may, and the disconnected title rides
    /// `set_title`, not a paint.
    #[test]
    fn a_cycle_cut_short_by_a_disconnect_stays_gated_until_rehydrate() {
        let mut lost = PullScheduler::new(true);
        assert!(lost.after_frame(true));
        lost.on_frame(&GridMsg::Scrolled {
            region_top: 0,
            region_bottom: 23,
            n_rows: 5,
            direction: ScrollDirection::Up,
        });
        assert!(!painted(&lost), "the rows of this cycle never arrived");

        // `install_new_session` builds the landing's scheduler here.
        let mut landed = PullScheduler::new(true).holding_gate(lost.cycle_open());
        assert!(
            !painted(&landed),
            "a redraw before the burst must not paint the half-cycle"
        );

        landed.on_frame(&GridMsg::RehydrateBegin);
        landed.on_frame(&GridMsg::RehydrateEnd);
        assert!(painted(&landed), "the burst restated the whole screen");
    }

    /// The rehydrate burst keeps its own boundary; the two gates are
    /// independent.
    #[test]
    fn a_rehydrating_shadow_paints_nothing_even_with_no_cycle_open() {
        assert!(!may_paint_grid(true, true, false));
        assert!(!may_paint_grid(false, false, false));
    }
}

#[cfg(test)]
mod image_source_tests {
    use super::ShadowImages;
    use felis_client_core::protocol::{ImageFormat, ImageMsg, ImageTarget};
    use felis_client_core::{ImageId, ImageShadow};
    use felis_render_core::ImageSource as _;

    fn header(id: u32) -> ImageMsg {
        ImageMsg::Header {
            id: ImageId(id),
            target: ImageTarget::New {
                width: 1,
                height: 1,
                format: ImageFormat::Rgba32,
                serial: None,
            },
        }
    }

    fn chunk(id: u32, bytes: &[u8]) -> ImageMsg {
        ImageMsg::Chunk {
            id: ImageId(id),
            bytes: bytes.to_vec().into(),
        }
    }

    /// The renderer re-uploads whatever `image_data` answers, so an
    /// image whose bytes are still arriving must answer nothing.
    #[test]
    fn an_image_still_in_transfer_supplies_no_pixels() {
        let mut shadow = ImageShadow::new();
        shadow.apply(&header(1)).unwrap();
        shadow.apply(&chunk(1, &[1, 2, 3, 4])).unwrap();
        shadow
            .apply(&ImageMsg::Complete { id: ImageId(1) })
            .unwrap();
        assert_eq!(
            ShadowImages(&shadow)
                .image_data(ImageId(1))
                .map(|d| d.pixels),
            Some(&[1, 2, 3, 4][..])
        );
        shadow.apply(&ImageMsg::Delete { id: ImageId(1) }).unwrap();
        shadow.apply(&header(2)).unwrap();
        assert!(ShadowImages(&shadow).image_data(ImageId(2)).is_none());
        shadow.apply(&chunk(2, &[9, 9])).unwrap();
        assert!(ShadowImages(&shadow).image_data(ImageId(2)).is_none());
    }
}

/// The renderer's patch-or-whole bookkeeping over the real shadow, with
/// the atlas slot modelled as a CPU-side texture.
#[cfg(test)]
mod partial_upload_tests {
    use std::collections::{HashMap, HashSet};
    use std::num::NonZeroU32;

    use felis_client_core::protocol::{ImageFormat, ImageMsg, ImageTarget, SourceRect};
    use felis_client_core::{ImageId, ImageShadow};
    use felis_render_core::{
        ImageData, ImageSource,
        image_upload::{ImageUpload, ResidentImages, rect_rows},
    };
    use proptest::prelude::*;

    use super::ShadowImages;

    const ID: ImageId = ImageId(1);
    const MAX_FRAMES: u32 = 3;

    #[derive(Debug, Clone)]
    enum Op {
        Transmit {
            width: u32,
            height: u32,
            rgb: bool,
        },
        /// A whole frame; `number` past the held count appends.
        Frame {
            number: u32,
        },
        Region {
            number: u32,
            rect: [u32; 4],
        },
        Show {
            number: u32,
        },
        Delete,
        /// A redraw that uploads everything pending.
        Draw,
        /// A redraw that leaves the image pending, as an occluded one is.
        Hidden,
        /// The sheet recycles: every slot's texels become garbage.
        Reset,
        /// The image's slot moves and it is queued again, as when the
        /// renderer reallocates it.
        Reallocate,
        /// Patches to another image, pushing this one's out of the
        /// shared edit ring.
        Elsewhere {
            count: usize,
        },
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            1 => (1u32..7, 1u32..7, any::<bool>())
                .prop_map(|(width, height, rgb)| Op::Transmit { width, height, rgb }),
            2 => (1..=MAX_FRAMES).prop_map(|number| Op::Frame { number }),
            6 => (1..=MAX_FRAMES, any::<[u32; 4]>())
                .prop_map(|(number, rect)| Op::Region { number, rect }),
            2 => (1..=MAX_FRAMES).prop_map(|number| Op::Show { number }),
            1 => Just(Op::Delete),
            4 => Just(Op::Draw),
            2 => Just(Op::Hidden),
            1 => Just(Op::Reset),
            1 => Just(Op::Reallocate),
            1 => (1usize..40).prop_map(|count| Op::Elsewhere { count }),
        ]
    }

    fn transfer(shadow: &mut ImageShadow, target: ImageTarget, bytes: Vec<u8>) {
        transfer_to(shadow, ID, target, bytes);
    }

    fn transfer_to(shadow: &mut ImageShadow, id: ImageId, target: ImageTarget, bytes: Vec<u8>) {
        shadow.apply(&ImageMsg::Header { id, target }).unwrap();
        shadow
            .apply(&ImageMsg::Chunk {
                id,
                bytes: bytes.into(),
            })
            .unwrap();
        shadow.apply(&ImageMsg::Complete { id }).unwrap();
    }

    const OTHER: ImageId = ImageId(2);
    const OTHER_IMAGE: ImageTarget = ImageTarget::New {
        width: 1,
        height: 1,
        format: ImageFormat::Rgba32,
        serial: None,
    };

    #[derive(Default)]
    struct CpuAtlas {
        resident: ResidentImages,
        slots: HashMap<ImageId, (u32, u32, Vec<u8>)>,
        whole: usize,
        patched: usize,
    }

    impl CpuAtlas {
        fn garble(&mut self) {
            for (_, _, texels) in self.slots.values_mut() {
                texels.fill(0xA5);
            }
        }

        fn upload(&mut self, id: ImageId, source: &impl ImageSource) {
            let Some(data) = source.image_data(id) else {
                return;
            };
            let slot = self.slots.entry(id).or_default();
            if (slot.0, slot.1) != (data.width, data.height) {
                *slot = (
                    data.width,
                    data.height,
                    vec![0xA5; (data.width * data.height * 4) as usize],
                );
                self.resident.forget(id);
            }
            let rects = match self.resident.plan(id, &data, source) {
                ImageUpload::Whole => {
                    self.whole += 1;
                    vec![SourceRect {
                        x: 0,
                        y: 0,
                        width: data.width,
                        height: data.height,
                    }]
                }
                ImageUpload::Rects(rects) => {
                    self.patched += 1;
                    rects
                }
            };
            let texels = &mut self.slots.get_mut(&id).unwrap().2;
            for rect in rects {
                write_rect(texels, &data, rect);
            }
            self.resident.uploaded(id, &data);
        }
    }

    fn write_rect(texels: &mut [u8], data: &ImageData<'_>, rect: SourceRect) {
        let (rows, stride) = rect_rows(data, rect);
        let bpp = data.format.bytes_per_pixel();
        for r in 0..rect.height as usize {
            for c in 0..rect.width as usize {
                let src = &rows[r * stride as usize + c * bpp..][..bpp];
                let at = ((rect.y as usize + r) * data.width as usize + rect.x as usize + c) * 4;
                texels[at..at + bpp].copy_from_slice(src);
                if bpp == 3 {
                    texels[at + 3] = 0xFF;
                }
            }
        }
    }

    fn rgba(data: &ImageData<'_>) -> Vec<u8> {
        match data.format {
            ImageFormat::Rgba32 => data.pixels.to_vec(),
            ImageFormat::Rgb24 => data
                .pixels
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 0xFF])
                .collect(),
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// Whatever arrived, was missed, or was evicted in between, a
        /// redraw leaves the slot showing exactly the displayed frame.
        #[test]
        fn a_redraw_leaves_the_slot_equal_to_the_displayed_frame(
            ops in prop::collection::vec(op(), 1..60),
        ) {
            let mut shadow = ImageShadow::new();
            transfer_to(&mut shadow, OTHER, OTHER_IMAGE, vec![0; 4]);
            let mut atlas = CpuAtlas::default();
            let mut pending: HashSet<ImageId> = HashSet::new();
            let mut seed = 0u8;
            let mut bytes = |len: usize| -> Vec<u8> {
                seed = seed.wrapping_add(1);
                (0..len).map(|i| seed.wrapping_mul(31).wrapping_add(i as u8)).collect()
            };
            for op in ops {
                let geometry = shadow.image(ID).map(|img| {
                    (img.width, img.height, img.format, img.frame_count(), img.frames.iter().all(|f| f.complete))
                });
                match (op, geometry) {
                    (Op::Transmit { width, height, rgb }, _) => {
                        let format = if rgb { ImageFormat::Rgb24 } else { ImageFormat::Rgba32 };
                        let len = (width * height) as usize * format.bytes_per_pixel();
                        let target = ImageTarget::New { width, height, format, serial: None };
                        transfer(&mut shadow, target, bytes(len));
                    }
                    (Op::Frame { number }, Some((w, h, format, held, _))) if number as usize <= held + 1 => {
                        let len = (w * h) as usize * format.bytes_per_pixel();
                        let number = NonZeroU32::new(number).unwrap();
                        transfer(&mut shadow, ImageTarget::Frame { number }, bytes(len));
                    }
                    (Op::Region { number, rect: [x, y, rw, rh] }, Some((w, h, format, held, true)))
                        if number as usize <= held =>
                    {
                        let (x, y) = (x % w, y % h);
                        let rect = SourceRect { x, y, width: 1 + rw % (w - x), height: 1 + rh % (h - y) };
                        let len = (rect.width * rect.height) as usize * format.bytes_per_pixel();
                        let number = NonZeroU32::new(number).unwrap();
                        transfer(&mut shadow, ImageTarget::Region { number, rect }, bytes(len));
                    }
                    (Op::Show { number }, Some(_)) => {
                        let number = NonZeroU32::new(number).unwrap();
                        shadow.apply(&ImageMsg::ShowFrame { id: ID, number }).unwrap();
                    }
                    (Op::Delete, _) => {
                        shadow.apply(&ImageMsg::Delete { id: ID }).unwrap();
                    }
                    (Op::Hidden, _) => pending.extend(shadow.take_dirty_images()),
                    (Op::Draw, _) => {
                        pending.extend(shadow.take_dirty_images());
                        let source = ShadowImages(&shadow);
                        for id in pending.drain() {
                            atlas.upload(id, &source);
                        }
                        if let Some(data) = source.image_data(ID) {
                            let slot = &atlas.slots[&ID];
                            prop_assert_eq!(&slot.2, &rgba(&data));
                        }
                    }
                    (Op::Reset, _) => {
                        atlas.garble();
                        atlas.resident.clear();
                        pending.extend(shadow.image(ID).map(|_| ID));
                    }
                    (Op::Elsewhere { count }, _) => {
                        let rect = SourceRect { x: 0, y: 0, width: 1, height: 1 };
                        let number = NonZeroU32::new(1).unwrap();
                        for _ in 0..count {
                            transfer_to(&mut shadow, OTHER, ImageTarget::Region { number, rect }, vec![1; 4]);
                        }
                    }
                    (Op::Reallocate, _) => {
                        atlas.garble();
                        atlas.resident.forget(ID);
                        pending.extend(shadow.image(ID).map(|_| ID));
                    }
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn a_patch_to_a_resident_frame_uploads_only_its_rectangle() {
        let mut shadow = ImageShadow::new();
        let target = ImageTarget::New {
            width: 1920,
            height: 1080,
            format: ImageFormat::Rgba32,
            serial: None,
        };
        transfer(&mut shadow, target, vec![0; 1920 * 1080 * 4]);
        let mut resident = ResidentImages::new();
        let source = ShadowImages(&shadow);
        let data = source.image_data(ID).unwrap();
        assert_eq!(resident.plan(ID, &data, &source), ImageUpload::Whole);
        resident.uploaded(ID, &data);

        let rect = SourceRect {
            x: 640,
            y: 320,
            width: 64,
            height: 64,
        };
        let number = NonZeroU32::new(1).unwrap();
        transfer(
            &mut shadow,
            ImageTarget::Region { number, rect },
            vec![1; 64 * 64 * 4],
        );
        let source = ShadowImages(&shadow);
        let data = source.image_data(ID).unwrap();
        assert_eq!(
            resident.plan(ID, &data, &source),
            ImageUpload::Rects(vec![rect])
        );
    }
}
