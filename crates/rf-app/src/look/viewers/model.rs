//! 3D models (what `rf_mesh::EXTENSIONS` lists), in DirectLook and in the preview pane: turned with the mouse, zoomed with the wheel,
//! moved with the right or middle button or Shift; a double click brings the first look back. Read and drawn by `rf-mesh` on the
//! processor, off the UI thread: while the model moves with one sample a pixel, then once more with smooth edges.
//!
//! A very large one is never waited for longer than it must be: a rough look at it is there before its file is read, it turns as a
//! coarse stand-in, and one that was on the screen a moment ago comes back as it was, without its file being read again.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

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
/// A model that takes longer than this, and has this many triangles, turns as its coarse stand-in (`Mesh::coarse`), or it would miss
/// frames of the screen; at rest it is always drawn whole.
const SLOW: Duration = Duration::from_millis(14);
const MANY: usize = 300_000;
/// From this many on the stand-in is made first, and is the first picture: the whole takes some tenths of a second to draw.
const HUGE: usize = 3_000_000;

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
    Ready,
    /// On the screen as it was left; its file is read when it is turned.
    Kept,
    Failed(SharedString),
    /// Reading it was stopped (Escape); a click begins again.
    Stopped,
}

/// What a picture was, or is to be, drawn from.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shot {
    camera: Camera,
    size: (u32, u32),
    quality: Quality,
    /// From all triangles, not from the stand-in.
    whole: bool,
}

#[derive(Debug, PartialEq)]
enum Next {
    Draw(Shot),
    /// The smooth picture is due in this time, unless the model moves again.
    Wait(Duration),
    Done,
}

/// The models there are to draw from.
#[derive(Clone, Copy)]
struct Have {
    whole: bool,
    /// A rough look or the coarse stand-in.
    rough: bool,
    /// What the last smooth picture of the whole took.
    cost: Option<Duration>,
}

/// What to draw next: `shown` is on the screen, `still` is how long the model has not moved.
fn next_shot(shown: Option<Shot>, camera: Camera, size: (u32, u32), still: Duration, have: Have) -> Next {
    let current = shown.filter(|s| s.camera == camera && s.size == size);
    let best = Shot { camera, size, quality: Quality::Fine, whole: have.whole };
    if current.is_some_and(|s| s.quality == Quality::Fine && (s.whole || !have.whole)) {
        return Next::Done;
    }
    if have.whole && have.cost.is_some_and(|c| c <= SMOOTH_WHILE_MOVING) {
        return Next::Draw(best);
    }
    let resting = still >= REST || shown.is_none();
    if current.is_some() {
        return if resting { Next::Draw(best) } else { Next::Wait(REST - still) };
    }
    // something at once, the best one after it
    let whole = have.whole && !(have.rough && have.cost.is_none_or(|c| c > SLOW));
    Next::Draw(Shot { quality: if resting { Quality::Fine } else { Quality::Fast }, whole, ..best })
}

/// A model that took a while to read, as it was last on the screen.
#[derive(Clone)]
struct Kept {
    path: PathBuf,
    stamp: Stamp,
    shot: Shot,
    picture: Arc<RenderImage>,
    rough: Option<Arc<Mesh>>,
    facts: Facts,
}

/// Size and time of the file, and of those beside it that its colours or its shape may come from.
type Stamp = [Option<(u64, SystemTime)>; 3];

/// Size and number of triangles.
type Facts = ([f32; 3], usize);

/// The last ones, the newest at the end. (WHY: who looks through a folder goes back and forth, and a file of a gigabyte was read from end
/// to end each time.) Only the picture and the stand-in, never the whole model: a few megabytes each.
static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
const KEPT_MOST: usize = 12;
const KEPT_BYTES: usize = 64 << 20;
/// One that is read faster than this is read again.
const WORTH_KEEPING: Duration = Duration::from_millis(60);

/// (It asks the disk: not on the interface thread.)
fn stamp(path: &Path) -> Stamp {
    let of = |p: &Path| std::fs::metadata(p).ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
    [of(path), of(&path.with_extension("mtl")), of(&path.with_extension("bin"))]
}

impl Kept {
    fn bytes(&self) -> usize {
        self.shot.size.0 as usize * self.shot.size.1 as usize * 4 + self.rough.as_ref().map_or(0, |m| m.tris.len() * 40)
    }

    fn find(path: &Path, stamp: &Stamp) -> Option<Kept> {
        KEPT.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|k| k.path == path && k.stamp == *stamp).cloned()
    }

    fn keep(self) {
        let mut all = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|k| k.path != self.path);
        all.push(self);
        while all.len() > KEPT_MOST || all.iter().map(Kept::bytes).sum::<usize>() > KEPT_BYTES {
            all.remove(0);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Turn,
    Move,
}

pub struct ModelView {
    path: PathBuf,
    state: State,
    /// An `.obj` that is a compiler's, not a model.
    other_file: bool,
    /// Which way is up, once the user said so.
    up: Option<rf_mesh::Up>,
    /// None until the size of the window's content is known.
    camera: Option<Camera>,
    /// The user has turned, moved or zoomed it.
    touched: bool,
    /// The place the model is drawn in, and the pixels to one unit of it.
    area: Bounds<Pixels>,
    scale: f32,
    picture: Option<Arc<RenderImage>>,
    shown: Option<Shot>,
    smooth_cost: Option<Duration>,
    whole: Option<Arc<Mesh>>,
    /// What stands in for a very large model before it is read (a glimpse of it) and while it moves (its coarse form).
    rough: Option<Arc<Mesh>>,
    rough_is_coarse: bool,
    facts: Option<Facts>,
    stamp: Stamp,
    /// Reading took long enough that the model is kept when another one is shown.
    worth_keeping: bool,
    moved: Option<Instant>,
    drag: Option<(Drag, Point<Pixels>)>,
    /// Set when the view goes, or on Escape: a big file still being read stops there and its memory is free again.
    cancel: Arc<AtomicBool>,
    drawing: Option<Task<()>>,
    /// It only waits for the model to rest: a movement does not wait for that, it begins anew.
    waiting: bool,
    /// The last picture made is not in the window yet. The next one waits for that: more of them than the screen shows are work for
    /// nothing, and each has to be handed to the graphics card on the interface thread.
    unpainted: bool,
    /// Stops the smooth picture of a large model that is being drawn: a hand that begins to turn it does not wait for that.
    stop_drawing: Option<Arc<AtomicBool>>,
    _coarse: Option<Task<()>>,
    _load: Task<()>,
}

impl ModelView {
    pub fn new(path: PathBuf, cx: &mut Context<Self>) -> Self {
        rf_mesh::calm_threads(rf_win::calm_thread);
        cx.on_release(|v: &mut Self, cx| {
            v.cancel.store(true, Ordering::Relaxed);
            v.interrupt();
            // (giving a gigabyte back takes the system a moment: not on this thread)
            if let Some(m) = v.whole.take() {
                cx.background_spawn(async move { drop(m) }).detach();
            }
            if let Some(p) = v.picture.take() {
                cx.drop_image(p, None);
            }
        })
        .detach();
        let mut v = Self {
            path,
            state: State::Loading,
            other_file: false,
            up: None,
            camera: None,
            touched: false,
            area: Bounds::default(),
            scale: 1.0,
            picture: None,
            shown: None,
            smooth_cost: None,
            whole: None,
            rough: None,
            rough_is_coarse: false,
            facts: None,
            stamp: Stamp::default(),
            worth_keeping: false,
            moved: None,
            drag: None,
            cancel: Arc::default(),
            drawing: None,
            waiting: false,
            unpainted: false,
            stop_drawing: None,
            _coarse: None,
            _load: Task::ready(()),
        };
        v.open(cx);
        v
    }

    /// Shows the model as it was left a moment ago, or reads it.
    fn open(&mut self, cx: &mut Context<Self>) {
        let file = self.path.clone();
        let look = cx.background_spawn(async move {
            let stamp = stamp(&file);
            (Kept::find(&file, &stamp), stamp)
        });
        self._load = cx.spawn(async move |this, cx| {
            let (kept, stamp) = look.await;
            let _ = this.update(cx, |v: &mut Self, cx| {
                v.stamp = stamp;
                let Some(k) = kept else { return v.load(cx) };
                v.state = State::Kept;
                v.up = Some(k.shot.camera.up);
                v.camera = Some(k.shot.camera);
                v.shown = Some(k.shot);
                v.picture = Some(k.picture);
                v.rough_is_coarse = k.rough.is_some();
                v.rough = k.rough;
                v.facts = Some(k.facts);
                v.worth_keeping = true;
                v.draw(cx);
                cx.notify();
            });
        });
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.state = State::Loading;
        self.cancel = Arc::default();
        // (before the reading, not beside it: from a file that is not in the system's memory yet both at once take ten times as long.
        //  It is there after a tenth of a second, or given up)
        let glimpse = self.rough.is_none().then(|| {
            let (file, stop) = (self.path.clone(), self.cancel.clone());
            cx.background_spawn(async move { rf_mesh::glimpse(&file, &stop) })
        });
        let stop = self.cancel.clone();
        let (path, file) = (self.path.clone(), self.path.clone());
        let has_coarse = self.rough_is_coarse;
        let read = move || {
            let started = Instant::now();
            let mesh = rf_mesh::load(&file, rf_mesh::MAX_FILE, &stop)?;
            let took = started.elapsed();
            let coarse = (mesh.tris.len() > HUGE && !has_coarse).then(|| mesh.coarse_until(&stop)).flatten();
            Ok((Arc::new(mesh), coarse.map(Arc::new), took))
        };
        self._load = cx.spawn(async move |this, cx| {
            if let Some(glimpse) = glimpse {
                if let Some(m) = glimpse.await {
                    let _ = this.update(cx, |v: &mut Self, cx| {
                        v.rough = Some(Arc::new(m));
                        v.draw(cx);
                    });
                }
            }
            let r = cx.background_spawn(async move { read() }).await;
            let _ = this.update(cx, |v: &mut Self, cx| {
                match r {
                    Ok((mesh, coarse, took)) => {
                        log::debug!("look model: {} triangles read in {took:?}", mesh.tris.len());
                        // a glimpse is only about as large as the model: unless the user has moved it, it is framed anew
                        if !v.rough_is_coarse && !v.touched {
                            v.camera = None;
                            v.shown = None;
                        }
                        v.interrupt();
                        v.facts = Some((mesh.size(), mesh.count));
                        v.worth_keeping = took >= WORTH_KEEPING;
                        if coarse.is_some() || !v.rough_is_coarse {
                            v.rough_is_coarse = coarse.is_some();
                            v.rough = coarse;
                        }
                        v.whole = Some(mesh);
                        v.state = State::Ready;
                    }
                    Err(e) => {
                        v.other_file = matches!(e, rf_mesh::Error::Empty) && path.extension().is_some_and(|x| x.eq_ignore_ascii_case("obj"));
                        log::warn!("look model {}: {e}", path.display());
                        v.rough = None;
                        v.facts = None;
                        if let Some(p) = v.picture.take() {
                            cx.drop_image(p, None);
                        }
                        v.state = State::Failed(match e {
                            rf_mesh::Error::TooBig => t!("Dosya önizleme için çok büyük").into(),
                            rf_mesh::Error::Empty => t!("Dosyada üçgen yok").into(),
                            rf_mesh::Error::Unsupported => t!("Dosya, desteklenmeyen bir biçimde yazılmış").into(),
                            e => e.to_string().into(),
                        });
                    }
                }
                v.draw(cx);
                cx.notify();
            });
        });
    }

    /// Stops a model that is not on the screen yet, or only roughly, and lets go of what was read of it. Says whether there was one to
    /// stop.
    pub fn stop(&mut self, cx: &mut Context<Self>) -> bool {
        let waits = matches!(self.state, State::Loading) || (matches!(self.state, State::Ready) && self.shown.is_none());
        if waits {
            self.cancel.store(true, Ordering::Relaxed);
            self.interrupt();
            self._load = Task::ready(());
            self.drawing = None;
            if let Some(m) = self.whole.take() {
                cx.background_spawn(async move { drop(m) }).detach();
            }
            self.state = State::Stopped;
            cx.notify();
        }
        waits
    }

    fn interrupt(&mut self) {
        if let Some(stop) = self.stop_drawing.take() {
            stop.store(true, Ordering::Relaxed);
        }
    }

    /// The file has a model's name and is none: whoever shows it shows what any other file of that kind has.
    pub fn is_other_file(&self) -> bool {
        self.other_file
    }

    fn pixels(&self) -> (u32, u32) {
        let side = |v: Pixels| (f32::from(v) * self.scale).round().max(0.0) as u32;
        (side(self.area.size.width), side(self.area.size.height))
    }

    fn placed(&mut self, area: Bounds<Pixels>, scale: f32, cx: &mut Context<Self>) {
        if self.area != area || self.scale != scale {
            let before = self.pixels();
            (self.area, self.scale) = (area, scale);
            if self.pixels() != before {
                if self.shown.is_some() {
                    self.moved = Some(Instant::now());
                }
                self.interrupt();
            }
        }
        // (asked for each time the window is drawn: the picture before is in it now)
        self.unpainted = false;
        self.draw(cx);
    }

    /// Draws the picture asked for, if it is not on the screen. One is made at a time: what the mouse does meanwhile goes into the
    /// next, so a slow model turns in larger steps and never falls behind the hand.
    fn draw(&mut self, cx: &mut Context<Self>) {
        let size = self.pixels();
        // what was kept is a picture and a stand-in: for any other look at it the file is needed
        if matches!(self.state, State::Kept) && size.0 > 0 && size.1 > 0 && self.shown.is_none_or(|s| s.size != size || Some(s.camera) != self.camera) {
            self.load(cx);
            cx.notify();
        }
        let busy = self.drawing.is_some() && !self.waiting;
        if busy || self.unpainted || self.next() == Next::Done {
            return;
        }
        self.waiting = false;
        self.drawing = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(next) = this.update(cx, |v, _| v.next()) else { return };
                let shot = match next {
                    Next::Done => break,
                    Next::Wait(time) => {
                        let _ = this.update(cx, |v, _| v.waiting = true);
                        cx.background_executor().timer(time).await;
                        continue;
                    }
                    Next::Draw(shot) => shot,
                };
                let _ = this.update(cx, |v, _| v.waiting = false);
                let stop = Arc::<AtomicBool>::default();
                let Ok((before, mesh)) = this.update(cx, |v, _| {
                    // (only the one that takes long: if each movement stopped the picture before it, none would ever be finished)
                    let long = shot.whole && shot.quality == Quality::Fine && v.smooth_cost.is_none_or(|c| c > SLOW);
                    v.stop_drawing = long.then(|| stop.clone());
                    (v.camera.is_none(), if shot.whole { v.whole.clone() } else { v.rough.clone() })
                }) else {
                    return;
                };
                let Some(mesh) = mesh else { break };
                let m = mesh.clone();
                let drawn = cx
                    .background_spawn(async move {
                        let mut camera = shot.camera;
                        if before {
                            camera.frame(&m, shot.size.0, shot.size.1);
                        }
                        let started = Instant::now();
                        let p = rf_mesh::render_until(&m, &camera, shot.size.0, shot.size.1, shot.quality, &stop)?;
                        Some((render_image(p), camera, started.elapsed()))
                    })
                    .await;
                let Some((picture, camera, took)) = drawn else { continue };
                let _ = this.update(cx, |v, cx| {
                    v.stop_drawing = None;
                    if before {
                        // (not when the up axis was changed, or the whole model came, while this was drawn: the next picture is framed anew)
                        if camera.up == v.up.unwrap_or(mesh.up) && (shot.whole || v.rough.as_ref().is_some_and(|r| Arc::ptr_eq(r, &mesh))) {
                            v.camera.get_or_insert(camera);
                        }
                        crate::look::trace::mark("3D model");
                        log::debug!("look model: first picture of {} triangles {took:?}", mesh.tris.len());
                    }
                    v.shown = Some(Shot { camera, ..shot });
                    v.unpainted = true;
                    v.drawing = None;
                    if let Some(old) = std::mem::replace(&mut v.picture, picture) {
                        cx.drop_image(old, None);
                    }
                    if shot.whole && shot.quality == Quality::Fine {
                        v.smooth_cost = Some(took);
                        if took > SLOW && mesh.tris.len() > MANY && v.rough.is_none() && v._coarse.is_none() {
                            v.make_coarse(mesh.clone(), cx);
                        }
                        v.keep();
                    }
                    cx.notify();
                });
                return;
            }
            let _ = this.update(cx, |v, _| v.drawing = None);
        }));
    }

    fn make_coarse(&mut self, mesh: Arc<Mesh>, cx: &mut Context<Self>) {
        let stop = self.cancel.clone();
        let work = cx.background_spawn(async move { mesh.coarse_until(&stop).map(Arc::new) });
        self._coarse = Some(cx.spawn(async move |this, cx| {
            let Some(made) = work.await else { return };
            let _ = this.update(cx, |v, _| {
                v.rough = Some(made);
                v.rough_is_coarse = true;
                v.keep();
            });
        }));
    }

    /// Remembers the picture on the screen, if it is the best one.
    fn keep(&self) {
        let (Some(picture), Some(shot), Some(facts), Some(whole)) = (&self.picture, self.shown, self.facts, &self.whole) else { return };
        if !self.worth_keeping || !shot.whole || shot.quality != Quality::Fine {
            return;
        }
        let small = (whole.tris.len() <= MANY).then(|| whole.clone());
        Kept { path: self.path.clone(), stamp: self.stamp, shot, picture: picture.clone(), rough: self.rough.clone().or(small), facts }.keep();
    }

    fn next(&self) -> Next {
        let Some(mesh) = self.whole.as_ref().or(self.rough.as_ref()) else { return Next::Done };
        let size = self.pixels();
        if size.0 == 0 || size.1 == 0 {
            return Next::Done;
        }
        let camera = self.camera.unwrap_or_else(|| Camera::new(self.up.unwrap_or(mesh.up)));
        // (held still in the middle of a drag, it is drawn smooth as well)
        let still = self.moved.map_or(REST, |t| t.elapsed());
        next_shot(self.shown, camera, size, still, Have { whole: self.whole.is_some(), rough: self.rough.is_some(), cost: self.smooth_cost })
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.camera = None;
        self.shown = None;
        self.touched = false;
        self.interrupt();
        self.draw(cx);
    }

    fn swap_up(&mut self, cx: &mut Context<Self>) {
        if let Some(m) = self.whole.as_ref().or(self.rough.as_ref()) {
            self.up = Some(self.up.unwrap_or(m.up).other());
            self.reset(cx);
        }
    }

    fn change(&mut self, f: impl FnOnce(&mut Camera), cx: &mut Context<Self>) {
        if let Some(c) = &mut self.camera {
            f(c);
            self.touched = true;
            self.moved = Some(Instant::now());
            self.interrupt();
            self.draw(cx);
        }
    }

    fn side(&self) -> f32 {
        f32::from(self.area.size.width.min(self.area.size.height)).max(1.0)
    }

    fn press(&mut self, how: Drag, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        if matches!(self.state, State::Stopped) {
            self.load(cx);
            cx.notify();
            if self.picture.is_none() {
                return;
            }
        }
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
        // (it zooms the model: the preview pane around it does not scroll as well)
        if self.camera.is_some() {
            cx.stop_propagation();
        }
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
        let mut facts: Vec<String> = Vec::new();
        if let Some((size, count)) = self.facts {
            let [x, y, z] = size.map(length);
            facts.push(format!("X {x} · Y {y} · Z {z}"));
            facts.push(format!("{} {}", grouped(count), t!("üçgen")));
        }
        // (the picture there is meanwhile is a rough one)
        match &self.state {
            State::Loading => facts.push(format!("{} {}", t!("Yükleniyor…"), t!("Esc ile durdurulur"))),
            State::Stopped => facts.push(format!("{} · {}", t!("Yükleme durduruldu"), t!("Yeniden yüklemek için tıklayın"))),
            _ => {}
        }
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
            .when(self.picture.is_some() && !facts.is_empty(), |d| {
                // (on a ground of its own: a model zoomed in runs under it)
                let ground = p.content_bg.opacity(0.8);
                d.child(v_flex().absolute().left(px(8.)).bottom(px(8.)).px_2().py_1().rounded(px(6.)).bg(ground).text_xs().text_color(p.text_secondary).children(facts))
            })
            .when(self.picture.is_none(), |d| {
                let note = match &self.state {
                    State::Failed(why) => v_flex().items_center().gap_2().child(t!("Bu 3B model açılamadı")).child(div().text_xs().text_color(p.text_secondary).child(why.clone())),
                    State::Stopped => v_flex().items_center().gap_2().child(t!("Yükleme durduruldu")).child(div().text_xs().text_color(p.text_secondary).child(t!("Yeniden yüklemek için tıklayın"))),
                    _ => v_flex().items_center().gap_2().text_color(p.text_secondary).child(t!("Yükleniyor…")).child(div().text_xs().child(t!("Esc ile durdurulur"))),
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
    use super::{Have, KEPT_MOST, Kept, Next, REST, Shot, grouped, length, next_shot, stamp};

    #[test]
    fn a_moving_model_is_drawn_fast_and_smooth_once_it_rests() {
        let (cam, size) = (Camera::new(Up::Z), (800, 600));
        let shot = |quality| Shot { camera: cam, size, quality, whole: true };
        let ms = Duration::from_millis;
        let have = |cost: u64| Have { whole: true, rough: false, cost: Some(ms(cost)) };
        // the first picture is the smooth one at once
        assert_eq!(next_shot(None, cam, size, ms(0), Have { cost: None, ..have(0) }), Next::Draw(shot(Quality::Fine)));
        let mut turned = cam;
        turned.orbit(0.1, 0.0);
        let after = |camera, quality| Next::Draw(Shot { camera, ..shot(quality) });
        assert_eq!(next_shot(Some(shot(Quality::Fine)), turned, size, ms(5), have(60)), after(turned, Quality::Fast));
        assert_eq!(next_shot(Some(shot(Quality::Fast)), cam, size, ms(40), have(60)), Next::Wait(REST - ms(40)));
        assert_eq!(next_shot(Some(shot(Quality::Fast)), cam, size, REST, have(60)), Next::Draw(shot(Quality::Fine)));
        assert_eq!(next_shot(Some(shot(Quality::Fine)), cam, size, REST, have(60)), Next::Done);
        // one that is quick to draw is smooth all along
        assert_eq!(next_shot(Some(shot(Quality::Fine)), turned, size, ms(5), have(4)), after(turned, Quality::Fine));
        // a window of another size asks for another picture
        assert_ne!(next_shot(Some(shot(Quality::Fine)), cam, (801, 600), REST, have(60)), Next::Done);
    }

    #[test]
    fn a_large_model_is_shown_roughly_first_and_turns_as_its_stand_in() {
        let (cam, size) = (Camera::new(Up::Z), (800, 600));
        let shot = |quality, whole| Shot { camera: cam, size, quality, whole };
        let ms = Duration::from_millis;
        let (glimpse, both) = (Have { whole: false, rough: true, cost: None }, Have { whole: true, rough: true, cost: None });
        // before the file is read: the rough one, and nothing after it until the whole is there
        assert_eq!(next_shot(None, cam, size, ms(0), glimpse), Next::Draw(shot(Quality::Fine, false)));
        assert_eq!(next_shot(Some(shot(Quality::Fine, false)), cam, size, REST, glimpse), Next::Done);
        assert_eq!(next_shot(Some(shot(Quality::Fine, false)), cam, size, REST, both), Next::Draw(shot(Quality::Fine, true)));
        let mut turned = cam;
        turned.orbit(0.1, 0.0);
        let after = |quality, whole| Next::Draw(Shot { camera: turned, ..shot(quality, whole) });
        for cost in [None, Some(ms(400))] {
            assert_eq!(next_shot(Some(shot(Quality::Fine, true)), turned, size, ms(5), Have { cost, ..both }), after(Quality::Fast, false));
        }
        // (one that turned out to be quick enough moves whole)
        assert_eq!(next_shot(Some(shot(Quality::Fine, true)), turned, size, ms(5), Have { cost: Some(ms(12)), ..both }), after(Quality::Fast, true));
        // a kept picture of the whole is as good as it gets while the file is not read
        assert_eq!(next_shot(Some(shot(Quality::Fine, true)), cam, size, REST, glimpse), Next::Done);
    }

    #[test]
    fn the_last_models_are_kept_until_their_file_changes_or_they_are_too_many() {
        let dir = std::env::temp_dir().join(format!("rf-kept-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |i: usize| dir.join(format!("{i}.obj"));
        let picture = std::sync::Arc::new(gpui_kit::RenderImage::new(Vec::<image::Frame>::new()));
        let keep = |i: usize, side: u32| {
            std::fs::write(file(i), "v 0 0 0").unwrap();
            let shot = Shot { camera: Camera::new(Up::Y), size: (side, side), quality: Quality::Fine, whole: true };
            Kept { path: file(i), stamp: stamp(&file(i)), shot, picture: picture.clone(), rough: None, facts: ([1.0; 3], i) }.keep();
        };
        let has = |i: usize| Kept::find(&file(i), &stamp(&file(i))).is_some();
        (0..KEPT_MOST + 1).for_each(|i| keep(i, 10));
        assert!(!has(0) && has(1) && has(KEPT_MOST));
        // the colours beside it, then the file itself
        std::fs::write(file(1).with_extension("mtl"), "newmtl a").unwrap();
        std::fs::write(file(2), "v 0 0 0\nv 1 1 1").unwrap();
        assert!(!has(1) && !has(2) && has(3));
        // large pictures push out more of them (64 MB in all)
        keep(20, 3500);
        assert!(has(20) && has(KEPT_MOST));
        keep(21, 3500);
        assert!(has(21) && !has(20) && !has(KEPT_MOST));
        let _ = std::fs::remove_dir_all(&dir);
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
