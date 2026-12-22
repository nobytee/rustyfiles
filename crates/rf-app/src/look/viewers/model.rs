//! 3D models (STL, OBJ): turned with the mouse, zoomed with the wheel, moved with the right or middle button or Shift; a double
//! click brings the first look back. Read and drawn by `rf-mesh` on the processor, off the UI thread: while the model moves with one
//! sample a pixel, then once more with smooth edges.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_mesh::{Camera, Mesh, Picture, Quality};

use crate::look::viewer::{MoreItem, Prepared, Probe, Viewer};
use crate::t;
use crate::theme::Palette;

/// How long after the last movement the smooth picture is drawn.
const REST: Duration = Duration::from_millis(140);
/// A model whose smooth picture takes no longer than this is drawn smooth while it moves, too.
const SMOOTH_WHILE_MOVING: Duration = Duration::from_millis(10);
/// A model that takes longer than this, and has this many triangles, turns as its coarse stand-in (`Mesh::coarse`); at rest it is
/// always drawn whole.
const SLOW: Duration = Duration::from_millis(40);
const MANY: usize = 300_000;

#[derive(Default)]
pub struct ModelViewer {
    view: Option<Entity<ModelView>>,
}

impl Viewer for ModelViewer {
    fn name(&self) -> &'static str {
        "model"
    }
    fn priority(&self) -> i32 {
        -2
    }
    fn can_handle(&self, f: &Probe) -> bool {
        // (by what is in it: a compiler's `.obj` stays with the hex viewer)
        f.is_file() && rf_mesh::is_mesh(&f.ext, &f.head)
    }
    fn prepare(&mut self, f: &Probe, cx: &mut App) -> Prepared {
        let path = f.path.clone();
        self.view = Some(cx.new(|cx| ModelView::new(path, cx)));
        let mut p = Prepared::new((900.0, 700.0), super::file_name(&f.path));
        p.drag_by_body = false;
        p
    }
    fn render(&mut self, _window: &mut Window, _cx: &mut App) -> AnyElement {
        self.view.as_ref().map_or_else(|| div().into_any_element(), |v| v.clone().into_any_element())
    }
    fn more_menu(&self) -> Vec<MoreItem> {
        let Some(v) = self.view.clone() else { return vec![] };
        let item = |label: &'static str, f: fn(&mut ModelView, &mut Context<ModelView>)| {
            let v = v.clone();
            MoreItem { label: label.into(), action: std::rc::Rc::new(move |_: &mut Window, cx: &mut App| v.update(cx, f)) }
        };
        vec![item(t!("Görünümü sıfırla"), |v, cx| v.reset(cx)), item(t!("Yukarı eksenini değiştir (Y/Z)"), |v, cx| v.swap_up(cx))]
    }
    fn cleanup(&mut self) {
        self.view = None;
    }
}

enum State {
    Loading,
    Ready(Arc<Mesh>),
    Failed(SharedString),
}

/// What a picture was, or is to be, drawn from.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shot {
    camera: Camera,
    size: (u32, u32),
    quality: Quality,
}

#[derive(Debug, PartialEq)]
enum Next {
    Draw(Shot),
    /// The smooth picture is due in this time, unless the model moves again.
    Wait(Duration),
    Done,
}

/// What to draw next: `shown` is on the screen, `still` is how long the model has not moved, `smooth_cost` what its last smooth
/// picture took.
fn next_shot(shown: Option<Shot>, camera: Camera, size: (u32, u32), still: Duration, smooth_cost: Option<Duration>) -> Next {
    let current = shown.filter(|s| s.camera == camera && s.size == size);
    let smooth = still >= REST || smooth_cost.is_some_and(|c| c <= SMOOTH_WHILE_MOVING) || shown.is_none();
    match current {
        Some(Shot { quality: Quality::Fine, .. }) => Next::Done,
        Some(_) if !smooth => Next::Wait(REST - still),
        _ => Next::Draw(Shot { camera, size, quality: if smooth { Quality::Fine } else { Quality::Fast } }),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Turn,
    Move,
}

struct ModelView {
    state: State,
    /// Which way is up, once the user said so.
    up: Option<rf_mesh::Up>,
    /// None until the size of the window's content is known.
    camera: Option<Camera>,
    /// The place the model is drawn in, and the pixels to one unit of it.
    area: Bounds<Pixels>,
    scale: f32,
    picture: Option<Arc<RenderImage>>,
    shown: Option<Shot>,
    smooth_cost: Option<Duration>,
    /// What stands in for a very large model while it moves, once it is made.
    coarse: Option<Arc<Mesh>>,
    _coarse: Option<Task<()>>,
    moved: Option<Instant>,
    drag: Option<(Drag, Point<Pixels>)>,
    /// Set when the view goes: a big file still being read stops there.
    cancel: Arc<AtomicBool>,
    drawing: Option<Task<()>>,
    _load: Task<()>,
}

impl ModelView {
    fn new(path: std::path::PathBuf, cx: &mut Context<Self>) -> Self {
        cx.on_release(|v: &mut Self, cx| {
            v.cancel.store(true, Ordering::Relaxed);
            if let Some(p) = v.picture.take() {
                cx.drop_image(p, None);
            }
        })
        .detach();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let file = path.clone();
        let read = cx.background_spawn(async move { rf_mesh::load(&file, rf_mesh::MAX_FILE, &stop) });
        let load = cx.spawn(async move |this, cx| {
            let r = read.await;
            let _ = this.update(cx, |v: &mut Self, cx| {
                v.state = match r {
                    Ok(m) => State::Ready(Arc::new(m)),
                    Err(e) => {
                        log::warn!("look model {}: {e}", path.display());
                        State::Failed(match e {
                            rf_mesh::Error::TooBig => t!("Dosya önizleme için çok büyük").into(),
                            rf_mesh::Error::Empty => t!("Dosyada üçgen yok").into(),
                            e => e.to_string().into(),
                        })
                    }
                };
                v.draw(cx);
                cx.notify();
            });
        });
        Self {
            state: State::Loading,
            up: None,
            camera: None,
            area: Bounds::default(),
            scale: 1.0,
            picture: None,
            shown: None,
            smooth_cost: None,
            coarse: None,
            _coarse: None,
            moved: None,
            drag: None,
            cancel,
            drawing: None,
            _load: load,
        }
    }

    fn pixels(&self) -> (u32, u32) {
        let side = |v: Pixels| (f32::from(v) * self.scale).round().max(0.0) as u32;
        (side(self.area.size.width), side(self.area.size.height))
    }

    fn placed(&mut self, area: Bounds<Pixels>, scale: f32, cx: &mut Context<Self>) {
        if self.area != area || self.scale != scale {
            (self.area, self.scale) = (area, scale);
            self.moved = Some(Instant::now());
            self.draw(cx);
        }
    }

    /// Keeps drawing until the picture on the screen is the one asked for. One picture is made at a time: what the mouse does
    /// meanwhile goes into the next, so a slow model turns in larger steps and never falls behind the hand.
    fn draw(&mut self, cx: &mut Context<Self>) {
        let State::Ready(mesh) = &self.state else { return };
        if self.drawing.is_some() {
            return;
        }
        let mesh = mesh.clone();
        self.drawing = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(next) = this.update(cx, |v, _| v.next()) else { return };
                let shot = match next {
                    Next::Done => break,
                    Next::Wait(time) => {
                        cx.background_executor().timer(time).await;
                        continue;
                    }
                    Next::Draw(shot) => shot,
                };
                let Ok((before, coarse)) = this.read_with(cx, |v, _| (v.camera.is_none(), v.coarse.clone())) else { return };
                let m = coarse.filter(|_| shot.quality == Quality::Fast).unwrap_or_else(|| mesh.clone());
                let (picture, camera, took) = cx
                    .background_spawn(async move {
                        let started = Instant::now();
                        let mut camera = shot.camera;
                        if before {
                            camera.frame(&m, shot.size.0, shot.size.1);
                        }
                        let p = rf_mesh::render(&m, &camera, shot.size.0, shot.size.1, shot.quality);
                        (render_image(p), camera, started.elapsed())
                    })
                    .await;
                let gone = this.update(cx, |v, cx| {
                    if before {
                        v.camera.get_or_insert(camera);
                        crate::look::trace::mark("3D model");
                        log::debug!("look model: {} triangles, first picture {took:?}", mesh.tris.len());
                    }
                    if shot.quality == Quality::Fine {
                        v.smooth_cost = Some(took);
                        if took > SLOW && mesh.tris.len() > MANY && v._coarse.is_none() {
                            v.make_coarse(mesh.clone(), cx);
                        }
                    }
                    v.shown = Some(Shot { camera, ..shot });
                    if let Some(old) = std::mem::replace(&mut v.picture, picture) {
                        cx.drop_image(old, None);
                    }
                    cx.notify();
                });
                if gone.is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |v, _| v.drawing = None);
        }));
    }

    fn make_coarse(&mut self, mesh: Arc<Mesh>, cx: &mut Context<Self>) {
        let work = cx.background_spawn(async move { Arc::new(mesh.coarse()) });
        self._coarse = Some(cx.spawn(async move |this, cx| {
            let made = work.await;
            let _ = this.update(cx, |v, _| v.coarse = Some(made));
        }));
    }

    fn next(&self) -> Next {
        let State::Ready(mesh) = &self.state else { return Next::Done };
        let size = self.pixels();
        if size.0 == 0 || size.1 == 0 {
            return Next::Done;
        }
        let camera = self.camera.unwrap_or_else(|| Camera::new(self.up.unwrap_or(mesh.up)));
        // (held still in the middle of a drag, it is drawn smooth as well)
        let still = self.moved.map_or(REST, |t| t.elapsed());
        next_shot(self.shown, camera, size, still, self.smooth_cost)
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.camera = None;
        self.shown = None;
        self.draw(cx);
    }

    fn swap_up(&mut self, cx: &mut Context<Self>) {
        if let State::Ready(m) = &self.state {
            self.up = Some(self.up.unwrap_or(m.up).other());
            self.reset(cx);
        }
    }

    fn change(&mut self, f: impl FnOnce(&mut Camera), cx: &mut Context<Self>) {
        if let Some(c) = &mut self.camera {
            f(c);
            self.moved = Some(Instant::now());
            self.draw(cx);
        }
    }

    fn side(&self) -> f32 {
        f32::from(self.area.size.width.min(self.area.size.height)).max(1.0)
    }

    fn press(&mut self, how: Drag, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        if how == Drag::Turn && ev.click_count == 2 {
            self.drag = None;
            self.reset(cx);
            return;
        }
        self.drag = Some((how, ev.position));
    }

    fn dragged(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((how, from)) = self.drag else { return };
        // let go outside the window
        if ev.pressed_button.is_none() {
            self.drag = None;
            return;
        }
        self.drag = Some((how, ev.position));
        let side = self.side();
        let (dx, dy) = (f32::from(ev.position.x - from.x) / side, f32::from(ev.position.y - from.y) / side);
        self.change(
            |c| match how {
                Drag::Turn => c.orbit(dx, dy),
                Drag::Move => c.pan = [c.pan[0] + dx, c.pan[1] + dy],
            },
            cx,
        );
    }

    fn wheel(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
        // (a notch and a touchpad's pixels count as in the picture viewer)
        let notches = match ev.delta {
            ScrollDelta::Pixels(p) => f32::from(p.y) / 100.0,
            ScrollDelta::Lines(l) => l.y / 3.0,
        };
        if notches == 0.0 {
            return;
        }
        let (at, side) = (ev.position - self.area.center(), self.side());
        self.change(|c| c.zoom_at(1.15f32.powf(notches), [f32::from(at.x) / side, f32::from(at.y) / side]), cx);
    }
}

fn render_image(p: Picture) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(p.width, p.height, p.data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

/// A length with four digits that count: `12.5`, `0.0375`, `1234`. The file does not say its unit.
fn length(v: f32) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let places = (3 - v.abs().log10().floor() as i32).clamp(0, 6) as usize;
    let s = format!("{v:.places$}");
    if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s }
}

/// 1234567 as `1 234 567` (narrow spaces: a dot or a comma means something else in half of the languages).
fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    out
}

impl Render for ModelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let me = cx.entity().downgrade();
        let facts = match &self.state {
            State::Ready(m) => {
                let [x, y, z] = m.size().map(length);
                Some((format!("X {x} · Y {y} · Z {z}"), format!("{} {}", grouped(m.tris.len()), t!("üçgen"))))
            }
            _ => None,
        };
        div()
            .id("look-model")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(p.content_bg)
            .text_color(p.text)
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let scale = window.scale_factor();
                        let _ = me.update(cx, |v, cx| v.placed(bounds, scale, cx));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, _, cx| v.press(if ev.modifiers.shift { Drag::Move } else { Drag::Turn }, ev, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|v, ev: &MouseDownEvent, _, cx| v.press(Drag::Move, ev, cx)))
            .on_mouse_down(MouseButton::Middle, cx.listener(|v, ev: &MouseDownEvent, _, cx| v.press(Drag::Move, ev, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|v, _: &MouseUpEvent, _, _| v.drag = None))
            .on_mouse_up(MouseButton::Right, cx.listener(|v, _: &MouseUpEvent, _, _| v.drag = None))
            .on_mouse_up(MouseButton::Middle, cx.listener(|v, _: &MouseUpEvent, _, _| v.drag = None))
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| v.dragged(ev, cx)))
            .on_scroll(cx.listener(|v, ev: &ScrollEvent, _, cx| v.wheel(ev, cx)))
            // (while the window is being sized the last picture is stretched evenly until the next one is there)
            .when_some(self.picture.clone(), |d, im| d.child(gpui_kit::img(im).absolute().inset_0().size_full().object_fit(ObjectFit::Contain)))
            .when_some(facts, |d, (size, count)| {
                // (on a ground of its own: a model zoomed in runs under it)
                let ground = p.content_bg.opacity(0.8);
                d.child(v_flex().absolute().left(px(8.)).bottom(px(8.)).px_2().py_1().rounded(px(6.)).bg(ground).text_xs().text_color(p.text_secondary).child(size).child(count))
            })
            .when(self.picture.is_none(), |d| {
                let note = match &self.state {
                    State::Failed(why) => v_flex().items_center().gap_2().child(t!("Bu 3B model açılamadı")).child(div().text_xs().text_color(p.text_secondary).child(why.clone())),
                    _ => v_flex().text_color(p.text_secondary).child(t!("Yükleniyor…")),
                };
                d.child(div().absolute().inset_0().flex().items_center().justify_center().child(note))
            })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rf_mesh::{Camera, Quality, Up};

    // (not `super::*`: GPUI has a `test` macro of its own)
    use super::{Next, REST, Shot, grouped, length, next_shot};

    #[test]
    fn a_moving_model_is_drawn_fast_and_smooth_once_it_rests() {
        let (cam, size) = (Camera::new(Up::Z), (800, 600));
        let shot = |quality| Shot { camera: cam, size, quality };
        let slow = Some(Duration::from_millis(60));
        let ms = Duration::from_millis;
        // the first picture is the smooth one at once
        assert_eq!(next_shot(None, cam, size, ms(0), None), Next::Draw(shot(Quality::Fine)));
        let mut turned = cam;
        turned.orbit(0.1, 0.0);
        let after = |camera, quality| Next::Draw(Shot { camera, size, quality });
        assert_eq!(next_shot(Some(shot(Quality::Fine)), turned, size, ms(5), slow), after(turned, Quality::Fast));
        assert_eq!(next_shot(Some(shot(Quality::Fast)), cam, size, ms(40), slow), Next::Wait(REST - ms(40)));
        assert_eq!(next_shot(Some(shot(Quality::Fast)), cam, size, REST, slow), Next::Draw(shot(Quality::Fine)));
        assert_eq!(next_shot(Some(shot(Quality::Fine)), cam, size, REST, slow), Next::Done);
        // one that is quick to draw is smooth all along
        assert_eq!(next_shot(Some(shot(Quality::Fine)), turned, size, ms(5), Some(ms(4))), after(turned, Quality::Fine));
        // a window of another size asks for another picture
        assert_ne!(next_shot(Some(shot(Quality::Fine)), cam, (801, 600), REST, slow), Next::Done);
    }

    #[test]
    fn lengths_and_counts_are_short() {
        for (v, s) in [(0.0, "0"), (12.5, "12.5"), (100.0, "100"), (1234.4, "1234"), (0.0375, "0.0375"), (25.396, "25.4"), (90210.0, "90210")] {
            assert_eq!(length(v), s);
        }
        assert_eq!(grouped(7), "7");
        assert_eq!(grouped(1234567), "1\u{202f}234\u{202f}567");
    }
}
