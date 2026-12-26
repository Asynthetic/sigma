//! Shows the current frame of each player and moves on with the display.

use std::{
    cell::RefCell, path::PathBuf, rc::Rc, slice, sync::Arc, thread::JoinHandle, time::Duration,
    time::Instant,
};

use gpui::{
    Bounds, Context, Corners, FocusHandle, IntoElement, KeyDownEvent, Pixels, Render, RenderImage,
    Window, black, canvas, div, point, prelude::*, px, size,
};
use image::{Frame, RgbaImage};
use objc2_core_video::{
    CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress,
};
use visual_manager_video::player::{Options, Output, Picture, Player, blank};

/// One frame that was drawn for the first time.
#[derive(Clone, Copy, Debug)]
pub struct Shown {
    pub time: Duration,
    pub generation: u64,
    pub at: Instant,
}

pub struct Tile {
    pub player: Player,
    /// Only for [`Output::Bgra`]: a copy that GPUI copies again into its atlas.
    image: Option<Arc<RenderImage>>,
    pub copying: Vec<f64>,
    pub shown: Rc<RefCell<Vec<Shown>>>,
}

pub struct Stage {
    pub tiles: Vec<Tile>,
    options: Options,
    focus: FocusHandle,
    ticking: bool,
    pub ticks: usize,
    evicting: bool,
    /// Time in the calls that hand a frame to GPUI, in milliseconds.
    pub painting: Rc<RefCell<Vec<f64>>>,
}

impl Stage {
    pub fn new(options: Options, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            tiles: Vec::new(),
            options,
            focus,
            ticking: false,
            ticks: 0,
            evicting: false,
            painting: Rc::default(),
        }
    }

    pub fn open(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        self.tiles = paths
            .iter()
            .map(|path| Tile {
                player: Player::open(path.clone(), self.options),
                image: None,
                copying: Vec::new(),
                shown: Rc::default(),
            })
            .collect();
        self.wake(window, cx);
    }

    /// Drops the frames as well, once GPUI has drawn without them.
    ///
    /// GPUI's texture cache then still holds those of the last second. CoreVideo
    /// lets go of them when a later texture is made, so a tiny one is drawn.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<JoinHandle<()>> {
        cx.notify();
        cx.spawn(async move |stage, cx| {
            let age = Duration::from_millis(1_200);
            cx.background_executor().timer(age).await;
            let _ = stage.update(cx, |stage, cx| {
                stage.evicting = true;
                cx.notify();
            });
        })
        .detach();
        let tiles = std::mem::take(&mut self.tiles);
        tiles
            .into_iter()
            .filter_map(|mut tile| {
                if let Some(image) = tile.image.take() {
                    let _ = window.drop_image(image);
                }
                tile.player.close()
            })
            .collect()
    }

    /// Looks for a new frame whenever the display is about to refresh. The window
    /// is only drawn when there is one. While everything is paused, nothing runs.
    pub fn wake(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ticking {
            self.ticking = true;
            cx.on_next_frame(window, Self::tick);
        }
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ticking = false;
        self.ticks += 1;
        let now = Instant::now();
        let (mut changed, mut active) = (false, false);
        for tile in &mut self.tiles {
            if let Some(picture) = tile.player.advance(now) {
                changed = true;
                if self.options.output == Output::Bgra {
                    let start = Instant::now();
                    let image = copy(picture);
                    tile.copying.push(start.elapsed().as_secs_f64() * 1e3);
                    if let Some(old) = tile.image.replace(image) {
                        let _ = window.drop_image(old);
                    }
                }
            }
            let player = &tile.player;
            active |= player.failure().is_none()
                && (player.is_waiting() || player.is_playing() && !player.has_ended());
        }
        if changed {
            cx.notify();
        }
        if active {
            self.wake(window, cx);
        }
    }

    pub fn play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.tiles.iter_mut().for_each(|tile| tile.player.play(now));
        self.wake(window, cx);
    }

    pub fn pause(&mut self) {
        let now = Instant::now();
        self.tiles
            .iter_mut()
            .for_each(|tile| tile.player.pause(now));
    }

    pub fn seek(&mut self, to: Duration, window: &mut Window, cx: &mut Context<Self>) {
        self.tiles.iter_mut().for_each(|tile| tile.player.seek(to));
        self.wake(window, cx);
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(player) = self.tiles.first().map(|tile| &tile.player) else {
            return;
        };
        let at = player.position(Instant::now());
        match event.keystroke.key.as_str() {
            "space" if player.is_playing() => self.pause(),
            "space" => self.play(window, cx),
            "left" => self.seek(at.saturating_sub(Duration::from_secs(5)), window, cx),
            "right" => self.seek(at + Duration::from_secs(5), window, cx),
            "q" => cx.quit(),
            _ => {}
        }
    }
}

impl Render for Stage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tiles: Vec<_> = self
            .tiles
            .iter()
            .filter_map(|tile| {
                let picture = tile.player.shown()?.clone();
                Some((picture, tile.image.clone(), tile.shown.clone()))
            })
            .collect();
        let painting = self.painting.clone();
        let evicting = std::mem::take(&mut self.evicting) && tiles.is_empty();
        div()
            .size_full()
            .bg(black())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        if evicting {
                            let corner = Bounds::new(bounds.origin, size(px(1.), px(1.)));
                            window.paint_surface(corner, blank().expect("memory"));
                        }
                        let columns = (tiles.len() as f32).sqrt().ceil().max(1.) as usize;
                        for (index, (picture, image, shown)) in tiles.into_iter().enumerate() {
                            let area = place(bounds, &picture, index, columns);
                            let (time, generation) = (picture.time, picture.generation);
                            let start = Instant::now();
                            match image {
                                Some(image) => {
                                    let corners = Corners::default();
                                    let _ =
                                        window.paint_image(area, area, corners, image, 0, false);
                                }
                                None => window.paint_surface(area, picture.surface),
                            }
                            painting
                                .borrow_mut()
                                .push(start.elapsed().as_secs_f64() * 1e3);
                            let mut shown = shown.borrow_mut();
                            let last = shown.last().map(|last| (last.time, last.generation));
                            if last != Some((time, generation)) {
                                shown.push(Shown {
                                    time,
                                    generation,
                                    at: Instant::now(),
                                });
                            }
                        }
                    },
                )
                .size_full(),
            )
    }
}

/// Fits the frame into its cell of the grid.
fn place(
    bounds: Bounds<Pixels>,
    picture: &Picture,
    index: usize,
    columns: usize,
) -> Bounds<Pixels> {
    let cell = size(
        bounds.size.width / columns as f32,
        bounds.size.height / columns as f32,
    );
    let origin = bounds.origin
        + point(
            cell.width * (index % columns) as f32,
            cell.height * (index / columns) as f32,
        );
    let width = CVPixelBufferGetWidth(&picture.surface) as f32;
    let height = CVPixelBufferGetHeight(&picture.surface) as f32;
    let scale = f32::from(cell.width / width).min(f32::from(cell.height / height));
    let fitted = size(px(width * scale), px(height * scale));
    let margin = point(
        (cell.width - fitted.width) / 2.,
        (cell.height - fitted.height) / 2.,
    );
    Bounds::new(origin + margin, fitted)
}

/// What an image needs: tight rows in memory of our own.
fn copy(picture: &Picture) -> Arc<RenderImage> {
    let buffer = &picture.surface;
    let (width, height) = (
        CVPixelBufferGetWidth(buffer),
        CVPixelBufferGetHeight(buffer),
    );
    let mut pixels = Vec::with_capacity(width * height * 4);
    // SAFETY: the memory is only read while it is locked, and has `height` rows of
    // `stride` bytes.
    unsafe {
        CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly);
        let stride = CVPixelBufferGetBytesPerRow(buffer);
        let base = CVPixelBufferGetBaseAddress(buffer).cast::<u8>();
        for row in slice::from_raw_parts(base, stride * height).chunks_exact(stride) {
            pixels.extend_from_slice(&row[..width * 4]);
        }
        CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly);
    }
    let image = RgbaImage::from_raw(width as u32, height as u32, pixels);
    Arc::new(RenderImage::new([Frame::new(image.expect("tight rows"))]))
}
