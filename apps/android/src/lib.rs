//! Android entry point: `NativeActivity` → `android_main` → eframe.
#![cfg(target_os = "android")]

use android_activity::AndroidApp;
use lazarus_core::base::Base;
use lazarus_core::hub::Hub;
use lazarus_core::platform::{self, Dirs};
use lazarus_ui::{app::App, clipboard, files, insets, keyboard, notify, sysprefs, ui::theme};
use std::sync::Arc;

#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    // Android's log can be read by other tools: grammers sometimes writes a whole message in it as a warning.
    let filter = android_logger::FilterBuilder::new().parse("info,grammers=error,iroh=warn,iroh_relay=warn,iroh_dns=warn,noq=warn,noq_proto=warn,netwatch=warn,portmapper=warn,swarm_discovery=warn").build();
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_filter(filter).with_tag("lazarus"),
    );
    lazarus_core::net::crypto_init();
    std::panic::set_hook(Box::new(|info| log::error!("panic: {info}")));
    if let Some(dir) = app.internal_data_path() {
        platform::init(Dirs::under(dir));
    }
    // System margins (bars, notch, keyboard) in physical pixels [top, right, bottom, left].
    let a = app.clone();
    insets::set_provider(move || system_insets(&a).unwrap_or([0.0; 4]));
    let a = app.clone();
    sysprefs::set_provider(move || system_prefs(&a).unwrap_or(sysprefs::Prefs { font_scale: 1.0, dark: None, high_contrast: false }));
    let (read, write) = (app.clone(), app.clone());
    clipboard::set_provider(
        move || clipboard_get(&read),
        move |t| {
            clipboard_set(&write, t);
        },
    );
    let a = app.clone();
    keyboard::set_provider(move |o| {
        if let Err(e) = typed_input::put_in_order(&a, o) {
            log::warn!("keyboard: {e}");
        }
    });
    let a = app.clone();
    files::set_provider(move |what_part| typed_input::pick(&a, what_part));
    let a = app.clone();
    platform::set_guard(move |code| {
        if let Err(e) = typed_input::keep(&a, code) {
            log::warn!("link: {e}");
        }
    });
    let a = app.clone();
    platform::set_mic_guard(move |yes| {
        if let Err(e) = typed_input::keep_mic(&a, yes) {
            log::warn!("call: {e}");
        }
    });
    let a = app.clone();
    lazarus_call::set_micro(move || typed_input::mic_allowed(&a));
    platform::set_page_web(web::Host(app.clone()));
    platform::set_vault(web::Host(app.clone()));
    // Notifications: internal broadcast to `Notif` (receiver not exported).
    let a = app.clone();
    notify::set_notifier(move |n| {
        let image = n.image.as_ref().and_then(|i| i.to_str()).unwrap_or_default();
        let texts = [("titre", n.title.as_str()), ("texte", &n.text), ("conv", &n.conv), ("image", image)];
        if broadcast(&a, "fr.lazarus.app.NOTIFIER", &texts, &[("sonne", n.rings)]).is_err() {
            log::warn!("notification: can't be sent");
        }
    });
    // Update: download with `DownloadManager`, then the system's installer, which refuses an APK with another
    // signature.
    let a = app.clone();
    lazarus_ui::upgrade::set_installer(move |url, callback| {
        let a = a.clone();
        std::thread::spawn(move || upgrade::installer(&a, &url, &*callback));
    });
    if ask_notification_permission(&app).is_err() {
        log::warn!("notification permission: can't be asked");
    }
    // `am start … --es demo 1`: fake conversations, nothing is stored.
    let demo = launch_extra(&app, "demo").is_some();
    if let Err(e) = launch(app, demo) {
        log::error!("start: {e}");
    }
}

fn launch(app: AndroidApp, demo: bool) -> Result<(), Box<dyn std::error::Error>> {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let handle = rt.handle().clone();
    let base = if demo { Base::in_memory()? } else { Base::open(&lazarus_core::folders::data()?.join("lazarus.db"))? };
    eframe::run_native(
        "Lazarus",
        eframe::NativeOptions { android_app: Some(app), ..Default::default() },
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            typed_input::plug_in(ctx.clone());
            let mut hub = Hub::new(base, Arc::new(move || ctx.request_repaint()))?;
            let d = if demo {
                lazarus_networks::run_demo(&mut hub, &handle);
                hub.medias().folder().to_path_buf()
            } else {
                let d = lazarus_core::folders::data()?;
                lazarus_networks::plug_in(&mut hub, &d, &handle)?;
                lazarus_networks::synchronise(&mut hub, &d, &handle)?;
                d
            };
            Ok(Box::new(App::new(hub, handle, d)))
        }),
    )?;
    Ok(())
}

/// `Configuration.fontScale` and `uiMode` (bits 0x30: 0x20 = night, 0x10 = day).
fn system_prefs(app: &AndroidApp) -> Option<lazarus_ui::sysprefs::Prefs> {
    use jni::objects::JObject;
    use std::mem::ManuallyDrop;
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    vm.attach_current_thread(|env| -> jni::errors::Result<lazarus_ui::sysprefs::Prefs> {
        let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
        let res =
            env.call_method(&*activity, jni::jni_str!("getResources"), jni::jni_sig!("()Landroid/content/res/Resources;"), &[])?.l()?;
        let conf =
            env.call_method(&res, jni::jni_str!("getConfiguration"), jni::jni_sig!("()Landroid/content/res/Configuration;"), &[])?.l()?;
        let font_scale = env.get_field(&conf, jni::jni_str!("fontScale"), jni::jni_sig!("F"))?.f()?;
        let ui_mode = env.get_field(&conf, jni::jni_str!("uiMode"), jni::jni_sig!("I"))?.i()?;
        let dark = match ui_mode & 0x30 {
            0x20 => Some(true),
            0x10 => Some(false),
            _ => None,
        };
        Ok(lazarus_ui::sysprefs::Prefs { font_scale, dark, high_contrast: false })
    })
    .ok()
}

fn system_insets(app: &AndroidApp) -> Option<[f32; 4]> {
    use jni::objects::{JIntArray, JObject};
    use std::mem::ManuallyDrop;
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    vm.attach_current_thread(|env| -> jni::errors::Result<Option<[f32; 4]>> {
        // `activity_as_ptr` is a global reference: don't free it at the end of the scope.
        let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
        let t = env.call_method(&*activity, jni::jni_str!("margins"), jni::jni_sig!("()[I"), &[])?.l()?;
        if t.is_null() {
            return Ok(None);
        }
        let t = env.cast_local::<JIntArray>(t)?;
        let mut v = [0; 4];
        t.get_region(env, 0, &mut v)?;
        Ok(Some(v.map(|x| x as f32)))
    })
    .ok()
    .flatten()
}

/// Explicit broadcast (the app's package) with text and boolean extras, received by a receiver that isn't exported.
fn broadcast(app: &AndroidApp, action: &str, texts: &[(&str, &str)], bools: &[(&str, bool)]) -> jni::errors::Result<()> {
    use jni::objects::{JObject, JString, JValue};
    use std::mem::ManuallyDrop;
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
        let act = JString::from_str(env, action)?;
        let intent =
            env.new_object(jni::jni_str!("android/content/Intent"), jni::jni_sig!("(Ljava/lang/String;)V"), &[JValue::Object(&act)])?;
        // Explicit intent: the receiver has no filter, a package alone wouldn't be enough to find it.
        let pkg = JString::from_str(env, "fr.lazarus.app")?;
        let class_of = JString::from_str(env, "fr.lazarus.app.Notif")?;
        env.call_method(
            &intent,
            jni::jni_str!("setClassName"),
            jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;"),
            &[JValue::Object(&pkg), JValue::Object(&class_of)],
        )?;
        for (k, v) in texts {
            let (k, v) = (JString::from_str(env, k)?, JString::from_str(env, v)?);
            env.call_method(
                &intent,
                jni::jni_str!("putExtra"),
                jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;"),
                &[JValue::Object(&k), JValue::Object(&v)],
            )?;
        }
        for (k, v) in bools {
            let k = JString::from_str(env, k)?;
            env.call_method(
                &intent,
                jni::jni_str!("putExtra"),
                jni::jni_sig!("(Ljava/lang/String;Z)Landroid/content/Intent;"),
                &[JValue::Object(&k), JValue::Bool(*v)],
            )?;
        }
        env.call_method(
            &*activity,
            jni::jni_str!("sendBroadcast"),
            jni::jni_sig!("(Landroid/content/Intent;)V"),
            &[JValue::Object(&intent)],
        )?;
        Ok(())
    })
}

/// Android 13+: asks for the permission to show notifications (no effect before, or if already granted / refused for
/// good: the system doesn't show the dialog again).
fn ask_notification_permission(app: &AndroidApp) -> jni::errors::Result<()> {
    use jni::objects::{JObject, JObjectArray, JString, JValue};
    use std::mem::ManuallyDrop;
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
        let perm = JString::from_str(env, "android.permission.POST_NOTIFICATIONS")?;
        // checkSelfPermission: 0 = granted.
        let state = env
            .call_method(
                &*activity,
                jni::jni_str!("checkSelfPermission"),
                jni::jni_sig!("(Ljava/lang/String;)I"),
                &[JValue::Object(&perm)],
            )?
            .i()?;
        if state == 0 {
            return Ok(());
        }
        let empty = JString::from_str(env, "")?;
        let board = JObjectArray::<JString>::new(env, 1, &empty)?;
        board.set_element(env, 0, &perm)?;
        env.call_method(
            &*activity,
            jni::jni_str!("requestPermissions"),
            jni::jni_sig!("([Ljava/lang/String;I)V"),
            &[JValue::Object(&board), JValue::Int(7)],
        )?;
        Ok(())
    })
}

/// Reads a text extra (`--es key value`) of the launch intent.
fn launch_extra(app: &AndroidApp, key: &str) -> Option<String> {
    use jni::objects::{JObject, JString, JValue};
    use std::mem::ManuallyDrop;
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    vm.attach_current_thread(|env| -> jni::errors::Result<Option<String>> {
        let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
        let intent = env.call_method(&*activity, jni::jni_str!("getIntent"), jni::jni_sig!("()Landroid/content/Intent;"), &[])?.l()?;
        if intent.is_null() {
            return Ok(None);
        }
        let key = JString::from_str(env, key)?;
        let v = env
            .call_method(
                &intent,
                jni::jni_str!("getStringExtra"),
                jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                &[JValue::Object(&key)],
            )?
            .l()?;
        if v.is_null() {
            return Ok(None);
        }
        let js = env.cast_local::<JString>(v)?;
        Ok(Some(js.try_to_string(env)?))
    })
    .ok()
    .flatten()
}

fn clipboard_manager<'a>(env: &mut jni::Env<'a>, app: &AndroidApp) -> jni::errors::Result<jni::objects::JObject<'a>> {
    use jni::objects::{JObject, JString, JValue};
    use std::mem::ManuallyDrop;
    let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
    let name = JString::from_str(env, "clipboard")?;
    env.call_method(
        &*activity,
        jni::jni_str!("getSystemService"),
        jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
        &[JValue::Object(&name)],
    )?
    .l()
}

/// Text of the clipboard (`ClipData.Item.coerceToText`).
fn clipboard_get(app: &AndroidApp) -> Option<String> {
    use jni::objects::{JObject, JString, JValue};
    use std::mem::ManuallyDrop;
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    vm.attach_current_thread(|env| -> jni::errors::Result<Option<String>> {
        let cm = clipboard_manager(env, app)?;
        if cm.is_null() {
            return Ok(None);
        }
        let clip = env.call_method(&cm, jni::jni_str!("getPrimaryClip"), jni::jni_sig!("()Landroid/content/ClipData;"), &[])?.l()?;
        if clip.is_null() || env.call_method(&clip, jni::jni_str!("getItemCount"), jni::jni_sig!("()I"), &[])?.i()? < 1 {
            return Ok(None);
        }
        let item = env
            .call_method(&clip, jni::jni_str!("getItemAt"), jni::jni_sig!("(I)Landroid/content/ClipData$Item;"), &[JValue::Int(0)])?
            .l()?;
        let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
        let cs = env
            .call_method(
                &item,
                jni::jni_str!("coerceToText"),
                jni::jni_sig!("(Landroid/content/Context;)Ljava/lang/CharSequence;"),
                &[JValue::Object(&activity)],
            )?
            .l()?;
        if cs.is_null() {
            return Ok(None);
        }
        let s = env.call_method(&cs, jni::jni_str!("toString"), jni::jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
        let js = env.cast_local::<JString>(s)?;
        Ok(Some(js.try_to_string(env)?))
    })
    .map_err(|e| log::warn!("clipboard (reading): {e}"))
    .ok()
    .flatten()
}

fn clipboard_set(app: &AndroidApp, text: &str) -> Option<()> {
    use jni::objects::{JString, JValue};
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let cm = clipboard_manager(env, app)?;
        let label = JString::from_str(env, "Lazarus")?;
        let txt = JString::from_str(env, text)?;
        let clip = env
            .call_static_method(
                jni::jni_str!("android/content/ClipData"),
                jni::jni_str!("newPlainText"),
                jni::jni_sig!("(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;"),
                &[JValue::Object(&label), JValue::Object(&txt)],
            )?
            .l()?;
        env.call_method(&cm, jni::jni_str!("setPrimaryClip"), jni::jni_sig!("(Landroid/content/ClipData;)V"), &[JValue::Object(&clip)])?;
        Ok(())
    })
    .map_err(|e| log::warn!("clipboard (writing): {e}"))
    .ok()
}

mod upgrade {
    use android_activity::AndroidApp;
    use jni::objects::{JObject, JString, JValue};
    use lazarus_ui::upgrade::Tracking;
    use std::mem::ManuallyDrop;
    use std::time::{Duration, Instant};

    const MIME: &str = "application/vnd.android.package-archive";
    const FILE: &str = "lazarus-maj.apk";
    // Constants of `DownloadManager` / `Intent` (avoids reading static fields).
    const STATUS_SUCCESS: i32 = 8;
    const STATUS_FAILURE: i32 = 16;
    const VISIBLE_AND_DONE: i32 = 1;
    const FLAG_READ_URI: i32 = 0x0000_0001;
    const FLAG_NEW_TASK: i32 = 0x1000_0000;
    const MAX_DELAY: Duration = Duration::from_secs(30 * 60);

    fn vm(app: &AndroidApp) -> jni::JavaVM {
        unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) }
    }

    fn activity<'a>(env: &mut jni::Env<'a>, app: &AndroidApp) -> ManuallyDrop<JObject<'a>> {
        // Global reference held by android-activity: don't free it.
        ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) })
    }

    fn manager<'a>(env: &mut jni::Env<'a>, app: &AndroidApp) -> jni::errors::Result<JObject<'a>> {
        let activity = activity(env, app);
        let name = JString::from_str(env, "download")?;
        env.call_method(
            &*activity,
            jni::jni_str!("getSystemService"),
            jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
            &[JValue::Object(&name)],
        )?
        .l()
    }

    /// Queues the download; returns its identifier.
    fn launch(app: &AndroidApp, url: &str) -> jni::errors::Result<i64> {
        vm(app).attach_current_thread(|env| -> jni::errors::Result<i64> {
            let activity = activity(env, app);
            let dm = manager(env, app)?;
            let folder = JString::from_str(env, "Download")?;
            let name = JString::from_str(env, FILE)?;
            // Deletes the APK of a previous update (otherwise DownloadManager appends “-1”).
            let dir = env
                .call_method(
                    &*activity,
                    jni::jni_str!("getExternalFilesDir"),
                    jni::jni_sig!("(Ljava/lang/String;)Ljava/io/File;"),
                    &[JValue::Object(&folder)],
                )?
                .l()?;
            if !dir.is_null() {
                let former = env.new_object(
                    jni::jni_str!("java/io/File"),
                    jni::jni_sig!("(Ljava/io/File;Ljava/lang/String;)V"),
                    &[JValue::Object(&dir), JValue::Object(&name)],
                )?;
                env.call_method(&former, jni::jni_str!("delete"), jni::jni_sig!("()Z"), &[])?;
            }
            let jurl = JString::from_str(env, url)?;
            let uri = env
                .call_static_method(
                    jni::jni_str!("android/net/Uri"),
                    jni::jni_str!("parse"),
                    jni::jni_sig!("(Ljava/lang/String;)Landroid/net/Uri;"),
                    &[JValue::Object(&jurl)],
                )?
                .l()?;
            let req = env.new_object(
                jni::jni_str!("android/app/DownloadManager$Request"),
                jni::jni_sig!("(Landroid/net/Uri;)V"),
                &[JValue::Object(&uri)],
            )?;
            let mime = JString::from_str(env, MIME)?;
            env.call_method(
                &req,
                jni::jni_str!("setMimeType"),
                jni::jni_sig!("(Ljava/lang/String;)Landroid/app/DownloadManager$Request;"),
                &[JValue::Object(&mime)],
            )?;
            let title = JString::from_str(env, "Lazarus update")?;
            env.call_method(
                &req,
                jni::jni_str!("setTitle"),
                jni::jni_sig!("(Ljava/lang/CharSequence;)Landroid/app/DownloadManager$Request;"),
                &[JValue::Object(&title)],
            )?;
            env.call_method(
                &req,
                jni::jni_str!("setNotificationVisibility"),
                jni::jni_sig!("(I)Landroid/app/DownloadManager$Request;"),
                &[JValue::Int(VISIBLE_AND_DONE)],
            )?;
            env.call_method(
                &req,
                jni::jni_str!("setDestinationInExternalFilesDir"),
                jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Landroid/app/DownloadManager$Request;"),
                &[JValue::Object(&activity), JValue::Object(&folder), JValue::Object(&name)],
            )?;
            env.call_method(
                &dm,
                jni::jni_str!("enqueue"),
                jni::jni_sig!("(Landroid/app/DownloadManager$Request;)J"),
                &[JValue::Object(&req)],
            )?
            .j()
        })
    }

    /// (status, bytes received, total size or -1).
    fn status(app: &AndroidApp, id: i64) -> jni::errors::Result<(i32, i64, i64)> {
        vm(app).attach_current_thread(|env| -> jni::errors::Result<(i32, i64, i64)> {
            let dm = manager(env, app)?;
            let q = env.new_object(jni::jni_str!("android/app/DownloadManager$Query"), jni::jni_sig!("()V"), &[])?;
            let ids = env.new_long_array(1)?;
            ids.set_region(env, 0, &[id])?;
            env.call_method(
                &q,
                jni::jni_str!("setFilterById"),
                jni::jni_sig!("([J)Landroid/app/DownloadManager$Query;"),
                &[JValue::Object(&ids)],
            )?;
            let c = env
                .call_method(
                    &dm,
                    jni::jni_str!("query"),
                    jni::jni_sig!("(Landroid/app/DownloadManager$Query;)Landroid/database/Cursor;"),
                    &[JValue::Object(&q)],
                )?
                .l()?;
            if c.is_null() {
                return Ok((STATUS_FAILURE, 0, -1));
            }
            let mut r = (STATUS_FAILURE, 0, -1);
            if env.call_method(&c, jni::jni_str!("moveToFirst"), jni::jni_sig!("()Z"), &[])?.z()? {
                let col = |env: &mut jni::Env, name: &str| -> jni::errors::Result<i32> {
                    let n = JString::from_str(env, name)?;
                    env.call_method(&c, jni::jni_str!("getColumnIndex"), jni::jni_sig!("(Ljava/lang/String;)I"), &[JValue::Object(&n)])?.i()
                };
                let (cs, cr, ct) = (col(env, "status")?, col(env, "bytes_so_far")?, col(env, "total_size")?);
                r.0 = env.call_method(&c, jni::jni_str!("getInt"), jni::jni_sig!("(I)I"), &[JValue::Int(cs)])?.i()?;
                r.1 = env.call_method(&c, jni::jni_str!("getLong"), jni::jni_sig!("(I)J"), &[JValue::Int(cr)])?.j()?;
                r.2 = env.call_method(&c, jni::jni_str!("getLong"), jni::jni_sig!("(I)J"), &[JValue::Int(ct)])?.j()?;
            }
            env.call_method(&c, jni::jni_str!("close"), jni::jni_sig!("()V"), &[])?;
            Ok(r)
        })
    }

    /// Opens the system's installer on the downloaded file.
    fn open_installer(app: &AndroidApp, id: i64) -> jni::errors::Result<bool> {
        vm(app).attach_current_thread(|env| -> jni::errors::Result<bool> {
            let activity = activity(env, app);
            let dm = manager(env, app)?;
            let uri = env
                .call_method(&dm, jni::jni_str!("getUriForDownloadedFile"), jni::jni_sig!("(J)Landroid/net/Uri;"), &[JValue::Long(id)])?
                .l()?;
            if uri.is_null() {
                return Ok(false);
            }
            let action = JString::from_str(env, "android.intent.action.VIEW")?;
            let intent = env.new_object(
                jni::jni_str!("android/content/Intent"),
                jni::jni_sig!("(Ljava/lang/String;)V"),
                &[JValue::Object(&action)],
            )?;
            let mime = JString::from_str(env, MIME)?;
            env.call_method(
                &intent,
                jni::jni_str!("setDataAndType"),
                jni::jni_sig!("(Landroid/net/Uri;Ljava/lang/String;)Landroid/content/Intent;"),
                &[JValue::Object(&uri), JValue::Object(&mime)],
            )?;
            env.call_method(
                &intent,
                jni::jni_str!("addFlags"),
                jni::jni_sig!("(I)Landroid/content/Intent;"),
                &[JValue::Int(FLAG_READ_URI | FLAG_NEW_TASK)],
            )?;
            env.call_method(
                &*activity,
                jni::jni_str!("startActivity"),
                jni::jni_sig!("(Landroid/content/Intent;)V"),
                &[JValue::Object(&intent)],
            )?;
            Ok(true)
        })
    }

    pub fn installer(app: &AndroidApp, url: &str, callback: &dyn Fn(Tracking)) {
        let id = match launch(app, url) {
            Ok(id) => id,
            Err(e) => {
                log::warn!("update: DownloadManager: {e}");
                return callback(Tracking::Failure("The download isn't possible.".into()));
            }
        };
        let beginning = Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            match status(app, id) {
                Ok((STATUS_SUCCESS, ..)) => break,
                Ok((STATUS_FAILURE, ..)) => {
                    return callback(Tracking::Failure("The download failed: check the connection and try again.".into()));
                }
                Ok((_, received, total)) => callback(Tracking::Progress(received.max(0) as u64, (total > 0).then_some(total as u64))),
                Err(e) => {
                    log::warn!("update: status: {e}");
                    return callback(Tracking::Failure("The download can't be followed.".into()));
                }
            }
            if beginning.elapsed() > MAX_DELAY {
                return callback(Tracking::Failure("The download takes too long: try again later.".into()));
            }
        }
        match open_installer(app, id) {
            Ok(true) => callback(Tracking::Launched),
            Ok(false) => callback(Tracking::Failure("The downloaded file can't be found.".into())),
            Err(e) => {
                log::warn!("update: installer: {e}");
                callback(Tracking::Failure("Android's installer can't be opened.".into()));
            }
        }
    }
}

/// Sign-in page and encryption by the Keystore: methods of `Fenetre.java`.
#[cfg(target_os = "android")]
mod web {
    use super::typed_input::with;
    use android_activity::AndroidApp;
    use jni::objects::{JString, JValue};
    use jni::strings::JNIStr;
    use lazarus_core::platform::{Vault, WebPage};

    pub struct Host(pub AndroidApp);

    impl Host {
        /// `String → String` method.
        fn text(&self, method: &JNIStr, t: &str) -> Option<String> {
            let r = with(&self.0, |env, a| {
                let t = JString::from_str(env, t)?;
                let sig = jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/String;");
                let r = env.call_method(a, method, sig, &[JValue::Object(&t)])?.l()?;
                if r.is_null() { Ok(None) } else { env.cast_local::<JString>(r)?.try_to_string(env).map(Some) }
            });
            r.unwrap_or_else(|e| {
                log::warn!("web page: {e}");
                None
            })
        }
    }

    impl WebPage for Host {
        fn open(&self, url: &str) {
            let r = with(&self.0, |env, a| {
                let u = JString::from_str(env, url)?;
                env.call_method(a, jni::jni_str!("webOpen"), jni::jni_sig!("(Ljava/lang/String;)V"), &[JValue::Object(&u)]).map(|_| ())
            });
            if let Err(e) = r {
                log::warn!("web page: {e}");
            }
        }

        fn closed(&self) -> bool {
            with(&self.0, |env, a| env.call_method(a, jni::jni_str!("webClosed"), jni::jni_sig!("()Z"), &[])?.z()).unwrap_or(true)
        }

        fn address(&self) -> String {
            let r = with(&self.0, |env, a| {
                let r = env.call_method(a, jni::jni_str!("webAddress"), jni::jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
                env.cast_local::<JString>(r)?.try_to_string(env)
            });
            r.unwrap_or_default()
        }

        fn cookies(&self, url: &str) -> String {
            self.text(jni::jni_str!("webCookies"), url).unwrap_or_default()
        }

        fn evaluate(&self, js: &str) -> Option<String> {
            self.text(jni::jni_str!("webEvaluate"), js)
        }

        fn close(&self) {
            let _ = with(&self.0, |env, a| env.call_method(a, jni::jni_str!("webClose"), jni::jni_sig!("()V"), &[]).map(|_| ()));
        }
    }

    impl Vault for Host {
        fn seal(&self, plain: &str) -> Option<String> {
            self.text(jni::jni_str!("seal"), plain)
        }

        fn open(&self, sealed: &str) -> Option<String> {
            self.text(jni::jni_str!("unseal"), sealed)
        }
    }
}

/// Exchanges with `Fenetre.java`: text field of the keyboard, gallery.
mod typed_input {
    use android_activity::AndroidApp;
    use eframe::egui;
    use jni::EnvUnowned;
    use jni::objects::{JClass, JObject, JString, JValue};
    use jni::sys::jint;
    use lazarus_ui::files::WhatPart;
    use lazarus_ui::keyboard::{self, Directive, rank, utf16};
    use std::mem::ManuallyDrop;
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock, PoisonError, mpsc};

    type Choice = Option<Result<PathBuf, String>>;
    static CTX: OnceLock<egui::Context> = OnceLock::new();
    static CHOICE: Mutex<Option<mpsc::Sender<Choice>>> = Mutex::new(None);
    static MIC: Mutex<Option<mpsc::Sender<bool>>> = Mutex::new(None);

    pub fn plug_in(ctx: egui::Context) {
        let _ = CTX.set(ctx);
    }

    fn redraw() {
        if let Some(c) = CTX.get() {
            c.request_repaint();
        }
    }

    pub fn with<T>(app: &AndroidApp, f: impl FnOnce(&mut jni::Env, &JObject) -> jni::errors::Result<T>) -> jni::errors::Result<T> {
        let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
        vm.attach_current_thread(|env| {
            // Global reference held by android-activity: don't free it.
            let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
            f(env, &activity)
        })
    }

    pub fn put_in_order(app: &AndroidApp, o: Directive<'_>) -> jni::errors::Result<()> {
        with(app, |env, a| {
            match o {
                Directive::Show => env.call_method(a, jni::jni_str!("showKeyboard"), jni::jni_sig!("()V"), &[])?,
                Directive::Hide => env.call_method(a, jni::jni_str!("hideKeyboard"), jni::jni_sig!("()V"), &[])?,
                Directive::Write { epoch, state, kind, show } => {
                    let t = JString::from_str(env, &state.text)?;
                    let pos = |n| JValue::Int(utf16(&state.text, n) as i32);
                    env.call_method(
                        a,
                        jni::jni_str!("write"),
                        jni::jni_sig!("(ILjava/lang/String;IIIZ)V"),
                        &[
                            JValue::Int(epoch),
                            JValue::Object(&t),
                            pos(state.beginning),
                            pos(state.end),
                            JValue::Int(kind as i32),
                            JValue::Bool(show),
                        ],
                    )?
                }
            };
            Ok(())
        })
    }

    pub fn keep(app: &AndroidApp, code: Option<&str>) -> jni::errors::Result<()> {
        with(app, |env, a| {
            let code = match code {
                Some(c) => JString::from_str(env, c)?.into(),
                None => JObject::null(),
            };
            env.call_method(a, jni::jni_str!("keep"), jni::jni_sig!("(Ljava/lang/String;)V"), &[JValue::Object(&code)]).map(|_| ())
        })
    }

    pub fn keep_mic(app: &AndroidApp, yes: bool) -> jni::errors::Result<()> {
        with(app, |env, a| env.call_method(a, jni::jni_str!("keepMic"), jni::jni_sig!("(Z)V"), &[JValue::Bool(yes)]).map(|_| ()))
    }

    /// Waits for the user's answer if they have to be asked for the microphone.
    pub fn mic_allowed(app: &AndroidApp) -> bool {
        let (tx, rx) = mpsc::channel();
        *MIC.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        match with(app, |env, a| env.call_method(a, jni::jni_str!("askMic"), jni::jni_sig!("()Z"), &[])?.z()) {
            Ok(true) => true,
            // Beyond a minute, the call no longer has any point.
            Ok(false) => rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap_or(false),
            Err(e) => {
                log::warn!("microphone: {e}");
                false
            }
        }
    }

    /// Opens the gallery, or the files, and waits for the answer. A choice left open is abandoned.
    pub fn pick(app: &AndroidApp, what_part: WhatPart) -> Choice {
        let what_part = match what_part {
            WhatPart::Images => 0,
            WhatPart::ImagesAndVideos => 1,
            WhatPart::File => 2,
        };
        let (tx, rx) = mpsc::channel();
        *CHOICE.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        let r = with(app, |env, a| env.call_method(a, jni::jni_str!("pick"), jni::jni_sig!("(I)V"), &[JValue::Int(what_part)]).map(|_| ()));
        if let Err(e) = r {
            log::warn!("gallery: {e}");
            return Some(Err("The gallery won't open.".into()));
        }
        rx.recv().ok().flatten()
    }

    fn text(env: &mut jni::Env, t: &JString) -> jni::errors::Result<Option<String>> {
        if t.is_null() { Ok(None) } else { t.try_to_string(env).map(Some) }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_typedText(
        mut env: EnvUnowned,
        _: JClass,
        epoch: jint,
        t: JString,
        beginning: jint,
        end: jint,
    ) {
        env.with_env(|env| -> jni::errors::Result<()> {
            if let Some(t) = text(env, &t)? {
                let (a, b) = (rank(&t, beginning.max(0) as usize), rank(&t, end.max(0) as usize));
                keyboard::typed_text(epoch, t, a.min(b), a.max(b));
                redraw();
            }
            Ok(())
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_validate(_: EnvUnowned, _: JClass) {
        keyboard::validate();
        redraw();
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_wake(_: EnvUnowned, _: JClass) {
        redraw();
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_mic(_: EnvUnowned, _: JClass, allowed: jni::sys::jboolean) {
        if let Some(tx) = MIC.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = tx.send(allowed);
        }
    }

    fn file(env: &mut jni::Env, path: &JString, error: &JString) -> jni::errors::Result<Choice> {
        Ok(match (text(env, path)?, text(env, error)?) {
            (Some(c), _) => Some(Ok(c.into())),
            (None, Some(e)) => Some(Err(e)),
            _ => None,
        })
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_prompt(mut env: EnvUnowned, _: JClass, t: JString) {
        env.with_env(|env| -> jni::errors::Result<()> {
            if let Some(t) = text(env, &t)? {
                lazarus_ui::files::receive_request(t);
                redraw();
            }
            Ok(())
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_touched(mut env: EnvUnowned, _: JClass, conv: JString) {
        env.with_env(|env| -> jni::errors::Result<()> {
            if let Some(t) = text(env, &conv)? {
                lazarus_ui::notify::touch(&t);
                redraw();
            }
            Ok(())
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_got(mut env: EnvUnowned, _: JClass, path: JString, error: JString) {
        env.with_env(|env| -> jni::errors::Result<()> {
            if let Some(f) = file(env, &path, &error)? {
                lazarus_ui::files::receive(f);
                redraw();
            }
            Ok(())
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_picked(mut env: EnvUnowned, _: JClass, path: JString, error: JString) {
        env.with_env(|env| -> jni::errors::Result<()> {
            let c = file(env, &path, &error)?;
            if let Some(tx) = CHOICE.lock().unwrap_or_else(PoisonError::into_inner).take() {
                let _ = tx.send(c);
            }
            Ok(())
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    }
}
