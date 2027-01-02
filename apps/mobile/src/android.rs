//! Android glue: logging, and the calls into the Java shim in `packaging/android/java`
//! (`EchoBookActivity` and `PlaybackService`). The shim keeps its state in static fields and
//! queues; Rust calls its static methods through JNI and polls, so nothing has to be registered
//! as a native method.

use std::io::{BufRead, BufReader};
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use echobook_core::locator::{AudioPosition, Position};

use echobook_player::engine::{Engine, State};
use echobook_player::remote::{Command, Remote};
use jni::JNIEnv;
use jni::JavaVM;
use jni::objects::{GlobalRef, JClass, JObject, JObjectArray, JString, JValue};

const ACTIVITY_CLASS: &str = "com.sepiidae.echobook.EchoBookActivity";
const SERVICE_CLASS: &str = "com.sepiidae.echobook.PlaybackService";

/// The NativeActivity's Java object (a global reference owned by android-activity).
static ACTIVITY: OnceLock<usize> = OnceLock::new();

/// Send `log` records, and anything written to stdout/stderr, to logcat (tag "EchoBook").
pub fn init(app: &android_activity::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("EchoBook"),
    );
    std::panic::set_hook(Box::new(|p| log::error!("panic: {p}")));
    redirect_stdio();
    let _ = ACTIVITY.set(app.activity_as_ptr() as usize);
}

fn redirect_stdio() {
    let mut fds = [0i32; 2];
    // SAFETY: plain libc calls on descriptors we own.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return;
        }
        libc::dup2(fds[1], 1);
        libc::dup2(fds[1], 2);
    }
    // SAFETY: fds[0] is the read end of the pipe just created, owned only here.
    let read = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    std::thread::spawn(move || {
        for line in BufReader::new(read).lines().map_while(Result::ok) {
            log::info!("{line}");
        }
    });
}

/// Run `f` with a JNI environment for this thread and the activity.
fn with_activity<T>(
    f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<T>,
) -> Result<T, String> {
    let ctx = ndk_context::android_context();
    // SAFETY: the VM pointer comes from android-activity, valid for the life of the process.
    let vm = unsafe { JavaVM::from_raw(ctx.vm().cast()) }.map_err(|e| e.to_string())?;
    let ptr = ACTIVITY
        .get()
        .copied()
        .map(|p| p as *mut std::ffi::c_void)
        .unwrap_or(ctx.context());
    // SAFETY: a global reference held by android-activity for as long as the activity lives;
    // JObject doesn't free it.
    let activity = unsafe { JObject::from_raw(ptr.cast()) };
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let r = f(&mut env, &activity);
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
    r.map_err(|e| e.to_string())
}

/// One of the app's own classes. FindClass only sees system classes on native threads, so go
/// through the activity's class loader; the result is kept.
fn app_class<'a>(
    env: &mut JNIEnv<'a>,
    activity: &JObject,
    name: &'static str,
) -> jni::errors::Result<JClass<'a>> {
    static CLASSES: Mutex<Vec<(&str, GlobalRef)>> = Mutex::new(Vec::new());
    let mut classes = CLASSES.lock().unwrap_or_else(|e| e.into_inner());
    let global = match classes.iter().find(|(n, _)| *n == name) {
        Some((_, g)) => g.clone(),
        None => {
            let loader = env
                .call_method(activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
                .l()?;
            let jname = env.new_string(name)?;
            let class = env
                .call_method(
                    &loader,
                    "loadClass",
                    "(Ljava/lang/String;)Ljava/lang/Class;",
                    &[(&jname).into()],
                )?
                .l()?;
            let g = env.new_global_ref(class)?;
            classes.push((name, g.clone()));
            g
        }
    };
    let local = env.new_local_ref(global.as_obj())?;
    Ok(JClass::from(local))
}

/// Space taken by the system bars and display cutout (left, top, right, bottom) and by the
/// on-screen keyboard (its height), in physical pixels.
pub fn insets() -> [f32; 5] {
    let r = with_activity(|env, act| {
        let cls = app_class(env, act, ACTIVITY_CLASS)?;
        let arr = env.call_static_method(&cls, "insets", "()[I", &[])?.l()?;
        let arr = jni::objects::JIntArray::from(arr);
        let mut v = [0i32; 5];
        env.get_int_array_region(&arr, 0, &mut v)?;
        Ok(v.map(|x| x as f32))
    });
    r.unwrap_or_default()
}

/// Show or hide the on-screen keyboard (a password keyboard for a password field).
pub fn show_keyboard(show: bool, password: bool) {
    let r = with_activity(|env, act| {
        let cls = app_class(env, act, ACTIVITY_CLASS)?;
        env.call_static_method(
            &cls,
            "showKeyboard",
            "(ZZ)V",
            &[JValue::Bool(show.into()), JValue::Bool(password.into())],
        )?;
        Ok(())
    });
    if let Err(e) = r {
        log::warn!("keyboard: {e}");
    }
}

/// The next thing the on-screen keyboard typed (see `ime`), if any.
pub fn take_text_input() -> Option<String> {
    let r = with_activity(|env, act| {
        let cls = app_class(env, act, ACTIVITY_CLASS)?;
        let s = env
            .call_static_method(&cls, "takeTextInput", "()Ljava/lang/String;", &[])?
            .l()?;
        if s.is_null() {
            return Ok(None);
        }
        Ok(Some(String::from(env.get_string(&JString::from(s))?)))
    });
    r.ok().flatten()
}

/// Light or dark system bar icons, to stay readable over the app's background.
pub fn set_light_bars(light: bool) {
    let r = with_activity(|env, act| {
        let cls = app_class(env, act, ACTIVITY_CLASS)?;
        env.call_static_method(&cls, "setLightBars", "(Z)V", &[JValue::Bool(light.into())])?;
        Ok(())
    });
    if let Err(e) = r {
        log::warn!("system bars: {e}");
    }
}

/// Whether the network is metered (mobile data). Asked at most every few seconds, from the
/// download threads; an error counts as not metered.
pub fn is_metered() -> bool {
    static LAST: Mutex<Option<(std::time::Instant, bool)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, v)) = *last
        && t.elapsed() < std::time::Duration::from_secs(5)
    {
        return v;
    }
    let v = with_activity(|env, act| {
        let cls = app_class(env, act, ACTIVITY_CLASS)?;
        env.call_static_method(&cls, "isMetered", "()Z", &[])?.z()
    })
    .unwrap_or_else(|e| {
        log::warn!("metered network check: {e}");
        false
    });
    *last = Some((std::time::Instant::now(), v));
    v
}

/// Back on the top screen: go to the home screen, keeping the app running.
pub fn move_to_back() {
    let r = with_activity(|env, act| {
        let cls = app_class(env, act, ACTIVITY_CLASS)?;
        env.call_static_method(&cls, "moveToBack", "()V", &[])?;
        Ok(())
    });
    if let Err(e) = r {
        log::warn!("move to back: {e}");
    }
}

/// Ask the user for files with the system picker and copy them into `dir`, returning the copies.
/// Blocks until the picker closes, so call it off the UI thread.
pub fn pick_files(dir: &Path) -> Vec<PathBuf> {
    let started = with_activity(|env, act| {
        let cls = app_class(env, act, ACTIVITY_CLASS)?;
        env.call_static_method(&cls, "pickFiles", "()Z", &[])?.z()
    });
    if started != Ok(true) {
        log::warn!("file picker: {started:?}");
        return Vec::new();
    }
    let picked: Vec<(String, i32)> = loop {
        std::thread::sleep(Duration::from_millis(150));
        let r = with_activity(|env, act| {
            let cls = app_class(env, act, ACTIVITY_CLASS)?;
            let arr = env
                .call_static_method(&cls, "takePicked", "()[Ljava/lang/String;", &[])?
                .l()?;
            if arr.is_null() {
                return Ok(None);
            }
            let arr = JObjectArray::from(arr);
            let n = env.get_array_length(&arr)?;
            let mut strings = Vec::new();
            for i in 0..n {
                let s = JString::from(env.get_object_array_element(&arr, i)?);
                strings.push(String::from(env.get_string(&s)?));
            }
            Ok(Some(strings))
        });
        match r {
            Ok(None) => continue,
            Ok(Some(s)) => {
                break s
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .filter_map(|[name, fd]| Some((name.clone(), fd.parse().ok()?)))
                    .collect();
            }
            Err(e) => {
                log::warn!("file picker: {e}");
                return Vec::new();
            }
        }
    };
    let mut out = Vec::new();
    for (name, fd) in picked {
        // SAFETY: the shim detached this descriptor from its ParcelFileDescriptor for us.
        let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        match echobook_core::import::import(file, &name, dir) {
            Ok(p) => out.push(p),
            Err(e) => log::warn!("couldn't copy {name}: {e}"),
        }
    }
    out
}

/// What the media notification shows.
#[derive(Debug, Clone, PartialEq)]
struct NowPlaying {
    title: String,
    subtitle: String,
    playing: bool,
    position_ms: u64,
    duration_ms: u64,
    speed: f32,
}

fn service_update(p: &NowPlaying) -> Result<(), String> {
    with_activity(|env, act| {
        let cls = app_class(env, act, SERVICE_CLASS)?;
        let title = env.new_string(&p.title)?;
        let subtitle = env.new_string(&p.subtitle)?;
        env.call_static_method(
            &cls,
            "update",
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;ZJJF)V",
            &[
                act.into(),
                (&title).into(),
                (&subtitle).into(),
                JValue::Bool(p.playing.into()),
                JValue::Long(p.position_ms as i64),
                JValue::Long(p.duration_ms as i64),
                JValue::Float(p.speed),
            ],
        )?;
        Ok(())
    })
}

fn service_stop() -> Result<(), String> {
    with_activity(|env, act| {
        let cls = app_class(env, act, SERVICE_CLASS)?;
        env.call_static_method(&cls, "stop", "(Landroid/content/Context;)V", &[act.into()])?;
        Ok(())
    })
}

fn service_poll() -> Result<Option<String>, String> {
    with_activity(|env, act| {
        let cls = app_class(env, act, SERVICE_CLASS)?;
        let s = env
            .call_static_method(&cls, "poll", "()Ljava/lang/String;", &[])?
            .l()?;
        if s.is_null() {
            return Ok(None);
        }
        Ok(Some(String::from(env.get_string(&JString::from(s))?)))
    })
}

/// Save the listening position straight to the recent items (the UI isn't running to do it).
/// When the UI comes back, its own copy saves a position at least as new.
fn save_position(dir: &Path, key: &Path, narration: bool, pos: AudioPosition) {
    let mut recents = echobook_core::recents::Recents::load(dir);
    let r = recents.update(key, |i| {
        if narration {
            i.audio_position = Some(pos);
        } else {
            i.position = Some(Position::Audio(pos));
        }
    });
    if let Err(e) = r {
        log::warn!("couldn't save the listening position: {e}");
    }
}

/// The audiobook the UI has loaded, for the media notification.
#[derive(Clone)]
pub struct MediaHandle {
    pub engine: Arc<Mutex<Engine>>,
    pub title: String,
    /// The recent item the audio belongs to, and whether it is an EPUB's narration (saved apart
    /// from the reading position), for saving the place while the UI isn't drawing.
    pub key: PathBuf,
    pub narration: bool,
    pub data_dir: Option<PathBuf>,
    /// Repaints the UI when a command from the notification changes something.
    pub ctx: egui::Context,
}

/// Keeps the playback service in step with the player, and applies the commands from its
/// notification, lock screen, headset and audio focus. Runs on its own thread, so it works while
/// the UI isn't drawing (screen off, app in the background).
pub struct MediaBridge {
    current: Mutex<Option<MediaHandle>>,
    /// When the UI last drew a frame.
    last_frame: Mutex<Instant>,
}

/// The UI saves the listening position while it draws. Once it has stopped (the screen is off,
/// the app in the background) for this long, the bridge saves it instead.
const UI_GONE: Duration = Duration::from_secs(3);
/// How often the bridge saves the position while playing in the background.
const BACKGROUND_SAVE_EVERY: Duration = Duration::from_secs(10);

impl MediaBridge {
    pub fn start() -> Arc<Self> {
        let bridge = Arc::new(Self {
            current: Mutex::new(None),
            last_frame: Mutex::new(Instant::now()),
        });
        let b = bridge.clone();
        std::thread::spawn(move || b.run());
        bridge
    }

    /// Called by the UI every frame with what is loaded (None when the player is closed).
    pub fn set(&self, handle: Option<MediaHandle>) {
        *self.last_frame.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        let mut cur = self.current.lock().unwrap_or_else(|e| e.into_inner());
        let same = match (&*cur, &handle) {
            (Some(a), Some(b)) => Arc::ptr_eq(&a.engine, &b.engine),
            (None, None) => true,
            _ => false,
        };
        if !same {
            *cur = handle;
        }
    }

    fn run(&self) {
        let mut remote = Remote::default();
        let mut engine_seen: Option<Arc<Mutex<Engine>>> = None;
        // The service starts the first time something plays and stays until the player closes.
        let mut service_on = false;
        let mut last: Option<NowPlaying> = None;
        let mut saved: Option<(AudioPosition, Instant)> = None;
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let handle = self
                .current
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let Some(h) = handle else {
                if service_on {
                    if let Err(e) = service_stop() {
                        log::warn!("playback service: {e}");
                    }
                    service_on = false;
                    last = None;
                }
                engine_seen = None;
                continue;
            };
            if !engine_seen
                .as_ref()
                .is_some_and(|e| Arc::ptr_eq(e, &h.engine))
            {
                engine_seen = Some(h.engine.clone());
                remote = Remote::default();
                saved = None;
            }
            let mut changed = false;
            while let Ok(Some(cmd)) = service_poll() {
                log::info!("media command: {cmd}");
                if let Some(c) = Command::parse(&cmd) {
                    let mut e = h.engine.lock().unwrap_or_else(|e| e.into_inner());
                    remote.apply(&mut e, c);
                    changed = true;
                }
            }
            if changed {
                h.ctx.request_repaint();
            }
            let now = {
                let e = h.engine.lock().unwrap_or_else(|e| e.into_inner());
                let s = e.status();
                let ui_gone = self
                    .last_frame
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .elapsed()
                    > UI_GONE;
                let pos = AudioPosition {
                    track: s.track,
                    ms: s.track_position_ms,
                };
                let due = match saved {
                    Some((p, at)) => {
                        p != pos
                            && (at.elapsed() >= BACKGROUND_SAVE_EVERY || s.state != State::Playing)
                    }
                    None => true,
                };
                if ui_gone
                    && due
                    && let Some(dir) = &h.data_dir
                {
                    save_position(dir, &h.key, h.narration, pos);
                    saved = Some((pos, Instant::now()));
                }
                let chapter = s
                    .chapter
                    .and_then(|i| e.chapters().get(i))
                    .map(|c| c.title.clone())
                    .unwrap_or_default();
                NowPlaying {
                    title: h.title.clone(),
                    subtitle: chapter,
                    playing: s.state == State::Playing,
                    position_ms: s.position_ms,
                    duration_ms: s.duration_ms,
                    speed: s.speed,
                }
            };
            if !service_on && !now.playing {
                continue;
            }
            // Send changes, and the position every few seconds so the lock screen keeps up.
            let due = match &last {
                None => true,
                Some(l) => {
                    l.title != now.title
                        || l.subtitle != now.subtitle
                        || l.playing != now.playing
                        || l.speed != now.speed
                        || l.position_ms.abs_diff(now.position_ms) > 5_000
                        || (!now.playing && l.position_ms != now.position_ms)
                }
            };
            if due {
                match service_update(&now) {
                    Ok(()) => {
                        service_on = true;
                        last = Some(now);
                    }
                    Err(e) => log::warn!("playback service: {e}"),
                }
            }
        }
    }
}
