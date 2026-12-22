//! 3D models (what `rf_mesh::EXTENSIONS` lists), in DirectLook and in the preview pane: turned with the mouse, zoomed with the wheel,
//! moved with the right or middle button or Shift; a double click brings the first look back. Read and drawn by `rf-mesh` on the
//! processor, off the UI thread: while the model moves with one sample a pixel, then once more with smooth edges.
//!
//! What is written in the file can be read instead: the buttons at the top change between the two, and in the preview pane the space bar,
//! once the model was clicked.
//!
//! A very large one is never waited for longer than it must be: a rough look at it is there before its file is read, it turns as a
//! coarse stand-in, and one that was on the screen a moment ago comes back as it was, without its file being read again.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::component::Sizable as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_mesh::pace::{HUGE, Have, MANY, Next, REST, SLOW, Shot, grouped, length, next_shot};
use rf_mesh::{Camera, Mesh, Picture, Quality};

use super::hex::HexView;
use super::text::TextView;
use crate::look::viewer::{MoreItem, Prepared, Probe, Viewer};
use crate::t;
use crate::theme::Palette;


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
        self.view = Some(cx.new(|cx| ModelView::new(path, false, cx)));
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
    fn on_key(&mut self, key: &str, mods: &Modifiers, _window: &mut Window, cx: &mut App) -> bool {
        self.view.as_ref().is_some_and(|v| v.update(cx, |v, cx| v.text_key(key, mods, cx)))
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

/// What is written in the file.
enum Written {
    Loading,
    Text(Entity<TextView>),
    Bytes(Entity<HexView>),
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
    slots: Vec<(u32, u32)>,
}

/// Size and time of the file, and of those beside it that its colours or its shape may come from.
type Stamp = [Option<(u64, SystemTime)>; 3];

/// Size and number of triangles.
type Facts = ([f32; 3], usize);

/// The colours the user gave the filaments, from the disk (DirectLook, the other viewer or VS Code may have changed them). Pictures with
/// other ones are forgotten.
fn take_filaments() {
    if rf_mesh::read_filaments() {
        forget_coloured();
    }
}

fn forget_coloured() {
    KEPT.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| k.slots.is_empty());
}

/// A small field of a colour. (The line around it is seen on white and on black.)
fn swatch(colour: u32, p: &Palette) -> Div {
    div().flex_shrink_0().size(px(16.)).rounded(px(4.)).border_1().border_color(p.text_tertiary).bg(gpui_kit::rgb(colour)).cursor_pointer()
}

/// A filament is being given another colour.
struct Choice {
    n: u32,
    now: u32,
    own: Option<OwnColour>,
}

/// Any colour: chosen on a field and a strip, or written as its code.
struct OwnColour {
    hsv: [f32; 3],
    code: Entity<InputState>,
    /// Where the field and the strip are, and which of them the mouse holds.
    places: [Bounds<Pixels>; 2],
    held: Option<usize>,
    _heard: Subscription,
}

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
    /// The filaments the file has only numbers for, with their colours here, and the one being given another.
    slots: Vec<(u32, u32)>,
    choice: Option<Choice>,
    /// Where the filaments are: a click there closes the choice by itself.
    slots_at: Bounds<Pixels>,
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
    /// The file's text is shown in place of the model. It is read when it is first asked for.
    reads: bool,
    written: Option<Written>,
    _written: Task<()>,
    /// In the preview pane a click gives it the keyboard, and the space bar changes between model and text. (DirectLook's window closes
    /// with the space bar, as it opened.)
    focus: Option<FocusHandle>,
}

impl ModelView {
    /// `keys`: the space bar is its own, see `focus`.
    pub fn new(path: PathBuf, keys: bool, cx: &mut Context<Self>) -> Self {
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
            slots: Vec::new(),
            choice: None,
            slots_at: Bounds::default(),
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
            reads: false,
            written: None,
            _written: Task::ready(()),
            focus: keys.then(|| cx.focus_handle()),
        };
        v.open(cx);
        v
    }

    /// Shows the model as it was left a moment ago, or reads it.
    fn open(&mut self, cx: &mut Context<Self>) {
        let file = self.path.clone();
        let look = cx.background_spawn(async move {
            take_filaments();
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
                v.slots = k.slots;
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
                        // (read again for other colours: the one from before was drawn meanwhile, and its picture is not this one's)
                        if v.whole.is_some() {
                            v.shown = None;
                        }
                        v.interrupt();
                        v.facts = Some((mesh.size(), mesh.count));
                        v.slots = mesh.slots.clone();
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

    /// Shows the file's text, or the model again.
    fn read_or_look(&mut self, reads: bool, cx: &mut Context<Self>) {
        self.reads = reads;
        self.drag = None;
        cx.notify();
        if !reads || self.written.is_some() {
            return;
        }
        self.written = Some(Written::Loading);
        let path = self.path.clone();
        let file = path.clone();
        // (a package is taken apart for it, and a slow disk may take its time: `None` stands for bytes)
        let read = cx.background_spawn(async move {
            match rf_mesh::source(&file) {
                Ok(rf_mesh::Source::File) => Some((rf_core::textload::TextFile::open(&file), true)),
                Ok(rf_mesh::Source::Text(t)) => Some((Ok(rf_core::textload::TextFile::from_memory(&file, t)), false)),
                Ok(rf_mesh::Source::Binary) => None,
                Err(e) => Some((Err(e), false)),
            }
        });
        self._written = cx.spawn(async move |this, cx| {
            let text = read.await;
            let _ = this.update(cx, |v: &mut Self, cx| {
                v.written = Some(match text {
                    Some((file, coloured)) => Written::Text(cx.new(|cx| TextView::of(&path, file, coloured, cx))),
                    None => Written::Bytes(cx.new(|_| HexView::new(&path))),
                });
                cx.notify();
            });
        });
    }

    /// Ctrl+A and Ctrl+C in the text. Says whether the key was for it.
    fn text_key(&mut self, key: &str, m: &Modifiers, cx: &mut Context<Self>) -> bool {
        let Some(Written::Text(text)) = self.written.as_ref().filter(|_| self.reads) else { return false };
        if !m.control || m.alt || m.shift || m.platform {
            return false;
        }
        match key {
            "a" => {
                text.update(cx, |t, cx| t.select_all(cx));
                true
            }
            "c" => text.update(cx, |t, cx| t.copy(cx)),
            _ => false,
        }
    }

    fn key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        if self.choice.is_some() && k.key == "escape" {
            self.choice = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // (the letters of a colour's code are no commands)
        if self.focus.is_none() || self.choice.as_ref().is_some_and(|c| c.own.is_some()) {
            return;
        }
        if k.key == "space" && !k.modifiers.modified() {
            // (a held key repeats: one change a press)
            if !ev.is_held {
                self.read_or_look(!self.reads, cx);
            }
            cx.stop_propagation();
        } else if self.text_key(&k.key, &k.modifiers, cx) {
            cx.stop_propagation();
        }
    }

    /// Gives filament `n` another colour, here and in every file that has only its number (`None`: the program's own). The model is read
    /// again: which of its triangles are that filament's is known only while it is read.
    fn recolour(&mut self, n: u32, colour: Option<u32>, cx: &mut Context<Self>) {
        self.choice = None;
        let taken = cx.background_spawn(async move {
            if let Err(e) = rf_mesh::save_filament(n, colour) {
                log::warn!("look model: the colour of filament {n} is not kept: {e}");
            }
            forget_coloured();
        });
        // (a coarse stand-in has the colours of before)
        self.rough = None;
        self.rough_is_coarse = false;
        self.worth_keeping = false;
        self.cancel.store(true, Ordering::Relaxed);
        self._load = cx.spawn(async move |this, cx| {
            taken.await;
            let _ = this.update(cx, |v: &mut Self, cx| {
                v.touched = true;
                v.shown = None;
                v.load(cx);
                cx.notify();
            });
        });
        cx.notify();
    }

    /// The filaments of a file that has no colours for them, and under a click the colours one can have.
    fn filaments(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let me = cx.entity().downgrade();
        let row = h_flex().relative().flex_wrap().gap_2().text_xs().text_color(p.text_secondary).children(self.slots.iter().map(|&(n, c)| {
            h_flex()
                .id(("look-filament", n as usize))
                .gap_1()
                .items_center()
                .cursor_pointer()
                .child(swatch(c, p).when(self.choice.as_ref().is_some_and(|c| c.n == n), |d| d.border_color(p.accent)))
                .child(n.to_string())
                .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Rengi dosyada yok; değiştirmek için tıklayın")).build(w, cx))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.choice = v.choice.take().is_none_or(|c| c.n != n).then_some(Choice { n, now: c, own: None });
                    cx.notify();
                }))
        }));
        let row = row.child(canvas(move |at, _, cx| drop(me.update(cx, |v, _| v.slots_at = at)), |_, _, _, _| {}).absolute().inset_0().size_full());
        // (a click here does not turn the model)
        v_flex().gap_2().items_start().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).children(self.choice.as_ref().map(|c| self.choice(c, p, cx))).child(row)
    }

    /// The palette, the same as in the other viewers, or the field, the strip and the code for any other colour. It lies over everything:
    /// the preview pane is hardly wider than it is, and often lower.
    fn choice(&self, choice: &Choice, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let n = choice.n;
        let button = |id: &'static str, label: &'static str, first: bool| {
            div()
                .id(id)
                .flex_1()
                .py(px(4.))
                .rounded(px(4.))
                .border_1()
                .border_color(p.border)
                .when(first, |d| d.bg(p.accent).text_color(p.accent_text))
                .when(!first, |d| d.hover(|d| d.bg(p.hover)))
                .cursor_pointer()
                .flex()
                .justify_center()
                .child(label)
        };
        let panel = v_flex()
            .occlude()
            .w(px(8. * 22. + 7. * 4. + 22.))
            .p(px(10.))
            .gap_2()
            .rounded(px(8.))
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            // (a ground of its own, never one that is seen through: the model is under it)
            .bg(if p.dark { rgb(0x2c2c2c) } else { rgb(0xffffff) })
            .text_xs()
            .text_color(p.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|v, ev: &MouseDownEvent, _, cx| {
                if !v.slots_at.contains(&ev.position) {
                    v.choice = None;
                    cx.notify();
                }
            }))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("{} {n}", t!("Filament"))));
        let panel = match &choice.own {
            None => panel
                .child(h_flex().flex_wrap().gap_1().children(rf_mesh::FILAMENT_COLOURS.iter().map(|&c| {
                    swatch(c, p)
                        .id(("look-filament-colour", c as usize))
                        .size(px(22.))
                        .when(c == choice.now, |d| d.border_2().border_color(p.text).shadow_md())
                        .hover(|d| d.border_2().border_color(p.text))
                        .on_click(cx.listener(move |v, _, _, cx| v.recolour(n, Some(c), cx)))
                })))
                .child(
                    h_flex()
                        .gap_1()
                        .child(button("look-filament-own", t!("Kendi rengim…"), false).on_click(cx.listener(|v, _, window, cx| v.own_colour(window, cx))))
                        .child(button("look-filament-default", t!("Varsayılan"), false).on_click(cx.listener(move |v, _, _, cx| v.recolour(n, None, cx)))),
                ),
            Some(own) => {
                let [hue, saturation, brightness] = own.hsv;
                let me = cx.entity().downgrade();
                // where it is, for the mouse
                let place = |i: usize| {
                    let me = me.clone();
                    canvas(
                        move |at, _, cx| {
                            let _ = me.update(cx, |v, _| {
                                if let Some(o) = v.choice.as_mut().and_then(|c| c.own.as_mut()) {
                                    o.places[i] = at;
                                }
                            });
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                    .size_full()
                };
                let mark = |x: f32, y: f32| {
                    div().absolute().left(relative(x)).top(relative(y)).child(
                        // (white within black, seen on every colour)
                        div().absolute().left(px(-6.)).top(px(-6.)).size(px(12.)).rounded_full().border_1().border_color(black()).child(div().size_full().rounded_full().border_2().border_color(white())),
                    )
                };
                let hold = |i: usize| {
                    cx.listener(move |v: &mut Self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>| {
                        cx.stop_propagation();
                        if let Some(o) = v.choice.as_mut().and_then(|c| c.own.as_mut()) {
                            o.held = Some(i);
                        }
                        v.pick(ev.position, window, cx);
                    })
                };
                let full = |hue: f32| Hsla::from(gpui_kit::rgb(rf_mesh::rgb([hue, 1.0, 1.0])));
                let sixth = |i: usize| div().flex_1().h_full().bg(linear_gradient(90., linear_color_stop(full(i as f32 / 6.0), 0.), linear_color_stop(full((i + 1) as f32 / 6.0), 1.)));
                panel
                    .child(
                        div()
                            .relative()
                            .h(px(110.))
                            .cursor_crosshair()
                            .child(div().absolute().inset_0().bg(linear_gradient(90., linear_color_stop(white(), 0.), linear_color_stop(full(hue), 1.))))
                            .child(div().absolute().inset_0().bg(linear_gradient(180., linear_color_stop(black().opacity(0.), 0.), linear_color_stop(black(), 1.))))
                            .child(place(0))
                            .child(mark(saturation, 1.0 - brightness))
                            .on_mouse_down(MouseButton::Left, hold(0)),
                    )
                    .child(div().relative().h(px(14.)).cursor_crosshair().child(h_flex().absolute().inset_0().children((0..6).map(sixth))).child(place(1)).child(mark(hue, 0.5)).on_mouse_down(MouseButton::Left, hold(1)))
                    .child(h_flex().gap_1().child(swatch(rf_mesh::rgb(own.hsv), p).w(px(32.)).h(px(24.))).child(div().flex_1().child(Input::new(&own.code).small())))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(button("look-filament-take", t!("Uygula"), true).on_click(cx.listener(|v, _, _, cx| v.take_own(cx))))
                            .child(button("look-filament-back", t!("İptal"), false).on_click(cx.listener(|v, _, _, cx| {
                                v.choice.iter_mut().for_each(|c| c.own = None);
                                cx.notify();
                            }))),
                    )
            }
        };
        deferred(anchored().anchor(Anchor::BottomLeft).snap_to_window_with_margin(px(8.)).child(panel)).with_priority(2).into_any_element()
    }

    /// From the palette to the field and the strip.
    fn own_colour(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choice) = &mut self.choice else { return };
        let code = cx.new(|cx| InputState::new(window, cx).default_value(rf_win::accent::to_hex(choice.now)));
        let heard = cx.subscribe_in(&code, window, |v: &mut Self, code, ev: &InputEvent, _, cx| match ev {
            InputEvent::PressEnter { .. } => v.take_own(cx),
            InputEvent::Change => {
                let written = rf_win::accent::parse_hex(&code.read(cx).value());
                if let (Some(c), Some(o)) = (written, v.choice.as_mut().and_then(|c| c.own.as_mut()))
                    // (the code of a colour that was just chosen on the field: a grey one would lose its place on the strip)
                    && rf_mesh::rgb(o.hsv) != c
                {
                    o.hsv = rf_mesh::hsv(c);
                    cx.notify();
                }
            }
            _ => {}
        });
        code.update(cx, |c, cx| c.focus(window, cx));
        choice.own = Some(OwnColour { hsv: rf_mesh::hsv(choice.now), code, places: [Bounds::default(); 2], held: None, _heard: heard });
        cx.notify();
    }

    fn take_own(&mut self, cx: &mut Context<Self>) {
        if let Some((n, own)) = self.choice.as_ref().and_then(|c| Some((c.n, c.own.as_ref()?))) {
            let colour = rf_mesh::rgb(own.hsv);
            self.recolour(n, Some(colour), cx);
        }
    }

    /// The mouse holds the field or the strip; outside them their edge counts.
    fn pick(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(o) = self.choice.as_mut().and_then(|c| c.own.as_mut()) else { return };
        let Some(i) = o.held else { return };
        let place = o.places[i];
        let part = |v: Pixels, from: Pixels, size: Pixels| (f32::from(v - from) / f32::from(size).max(1.0)).clamp(0.0, 1.0);
        let x = part(at.x, place.origin.x, place.size.width);
        if i == 1 {
            o.hsv[0] = x;
        } else {
            (o.hsv[1], o.hsv[2]) = (x, 1.0 - part(at.y, place.origin.y, place.size.height));
        }
        let (code, text) = (o.code.clone(), rf_win::accent::to_hex(rf_mesh::rgb(o.hsv)));
        code.update(cx, |c, cx| c.set_value(text, window, cx));
        cx.notify();
    }

    /// The buttons at the top: which axis is up (over the model only), and the two of what is shown.
    fn switch(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let keys = self.focus.is_some();
        let side = |reads: bool, label: &'static str, cx: &mut Context<Self>| {
            let on = self.reads == reads;
            div()
                .id(label)
                .px_2()
                .py(px(3.))
                .rounded(px(4.))
                .text_color(if on { p.text } else { p.text_secondary })
                .when(on, |d| d.bg(p.pressed))
                .when(!on, |d| d.hover(|d| d.bg(p.hover)))
                .when(keys, |d| d.tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Boşluk tuşu da değiştirir")).build(w, cx)))
                .on_click(cx.listener(move |v, _, _, cx| v.read_or_look(reads, cx)))
                .child(label)
        };
        h_flex()
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(6.))
            .border_1()
            .border_color(p.border)
            .bg(p.content_bg.opacity(0.9))
            .text_xs()
            // (it does not turn the model below it)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(self.whole.as_ref().or(self.rough.as_ref()).filter(|_| !self.reads).map(|m| {
                div()
                    .id("look-up-axis")
                    .px_2()
                    .py(px(3.))
                    .rounded(px(4.))
                    .text_color(p.text_secondary)
                    .hover(|d| d.bg(p.hover))
                    .tooltip(|w, cx| gpui_kit::component::tooltip::Tooltip::new(t!("Yukarı eksenini değiştir (Y/Z)")).build(w, cx))
                    .on_click(cx.listener(|v, _, _, cx| v.swap_up(cx)))
                    .child(if self.up.unwrap_or(m.up) == rf_mesh::Up::Y { "Y ↑" } else { "Z ↑" })
            }))
            .child(side(false, t!("3B görünüm"), cx))
            .child(side(true, t!("Kaynak"), cx))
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
        Kept { path: self.path.clone(), stamp: self.stamp, shot, picture: picture.clone(), rough: self.rough.clone().or(small), facts, slots: self.slots.clone() }.keep();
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
            cx.notify();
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
        let switch = self.switch(&p, cx);
        let filaments = (!self.slots.is_empty()).then(|| self.filaments(&p, cx));
        let focus = self.focus.clone();
        let whole = div()
            .id("look-model")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(p.content_bg)
            .text_color(p.text)
            .when_some(focus, |d, f| {
                let to = f.clone();
                // (also when the text below keeps the click for itself)
                d.track_focus(&f).capture_any_mouse_down(move |_, window, cx| window.focus(&to, cx)).on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| v.key(ev, cx)))
            });
        if self.reads {
            let text = match &self.written {
                Some(Written::Text(t)) => t.clone().into_any_element(),
                Some(Written::Bytes(b)) => b.clone().into_any_element(),
                _ => div().size_full().flex().items_center().justify_center().text_color(p.text_secondary).child(t!("Yükleniyor…")).into_any_element(),
            };
            return whole.child(
                v_flex()
                    .size_full()
                    .child(h_flex().w_full().flex_shrink_0().justify_end().p(px(8.)).child(switch))
                    .child(div().w_full().flex_1().min_h_0().overflow_hidden().child(text)),
            );
        }
        let held = me.clone();
        whole
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let scale = window.scale_factor();
                        let _ = me.update(cx, |v, cx| v.placed(bounds, scale, cx));
                    },
                    // The window's own listeners: a drag goes on while the pointer is outside the pane or the window (the window holds the mouse
                    // from the press), which those of the element would not hear.
                    move |_, _, window, _| {
                        let me = held.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                            if phase == DispatchPhase::Capture {
                                let _ = me.update(cx, |v, cx| {
                                    v.dragged(ev, cx);
                                    if ev.pressed_button.is_some() {
                                        v.pick(ev.position, window, cx);
                                    }
                                });
                            }
                        });
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture {
                                let _ = held.update(cx, |v, _| {
                                    v.drag = None;
                                    v.choice.iter_mut().filter_map(|c| c.own.as_mut()).for_each(|o| o.held = None);
                                });
                            }
                        });
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, _, cx| v.press(if ev.modifiers.shift { Drag::Move } else { Drag::Turn }, ev, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|v, ev: &MouseDownEvent, _, cx| v.press(Drag::Move, ev, cx)))
            .on_mouse_down(MouseButton::Middle, cx.listener(|v, ev: &MouseDownEvent, _, cx| v.press(Drag::Move, ev, cx)))
            .on_scroll(cx.listener(|v, ev: &ScrollEvent, _, cx| v.wheel(ev, cx)))
            // (while the window is being sized the last picture is stretched evenly until the next one is there)
            .when_some(self.picture.clone(), |d, im| d.child(gpui_kit::img(im).absolute().inset_0().size_full().object_fit(ObjectFit::Contain)))
            .when(self.picture.is_some() && !facts.is_empty(), |d| {
                // (on a ground of its own: a model zoomed in runs under it)
                let ground = p.content_bg.opacity(0.8);
                d.child(v_flex().absolute().left(px(8.)).bottom(px(8.)).px_2().py_1().rounded(px(6.)).bg(ground).text_xs().text_color(p.text_secondary).children(filaments.map(|f| f.py_1())).children(facts))
            })
            .when(self.picture.is_none(), |d| {
                let note = match &self.state {
                    State::Failed(why) => v_flex().items_center().gap_2().child(t!("Bu 3B model açılamadı")).child(div().text_xs().text_color(p.text_secondary).child(why.clone())),
                    State::Stopped => v_flex().items_center().gap_2().child(t!("Yükleme durduruldu")).child(div().text_xs().text_color(p.text_secondary).child(t!("Yeniden yüklemek için tıklayın"))),
                    _ => v_flex().items_center().gap_2().text_color(p.text_secondary).child(t!("Yükleniyor…")).child(div().text_xs().child(t!("Esc ile durdurulur"))),
                };
                d.child(div().absolute().inset_0().flex().items_center().justify_center().child(note))
            })
            .child(div().absolute().top(px(8.)).right(px(8.)).child(switch))
    }
}

#[cfg(test)]
mod tests {
    use rf_mesh::{Camera, Quality, Up};

    // (not `super::*`: GPUI has a `test` macro of its own)
    use super::{KEPT_MOST, Kept, Shot, stamp};

    #[test]
    fn the_last_models_are_kept_until_their_file_changes_or_they_are_too_many() {
        let dir = std::env::temp_dir().join(format!("rf-kept-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |i: usize| dir.join(format!("{i}.obj"));
        let picture = std::sync::Arc::new(gpui_kit::RenderImage::new(Vec::<image::Frame>::new()));
        let keep = |i: usize, side: u32| {
            std::fs::write(file(i), "v 0 0 0").unwrap();
            let shot = Shot { camera: Camera::new(Up::Y), size: (side, side), quality: Quality::Fine, whole: true };
            Kept { path: file(i), stamp: stamp(&file(i)), shot, picture: picture.clone(), rough: None, facts: ([1.0; 3], i), slots: Vec::new() }.keep();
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
}
