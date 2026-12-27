//! Point d'entrée Android : `NativeActivity` → `android_main` → eframe.
#![cfg(target_os = "android")]

use android_activity::AndroidApp;
use lazarus_core::base::Base;
use lazarus_core::hub::Hub;
use lazarus_core::platform::{self, Dirs};
use lazarus_ui::{app::App, clavier, clipboard, fichiers, insets, notify, sysprefs, ui::theme};
use std::sync::Arc;

#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    // Le journal Android est lisible par d'autres outils : grammers y écrit parfois un message entier en avertissement.
    let filtre = android_logger::FilterBuilder::new().parse("info,grammers=error,iroh=warn,iroh_relay=warn,iroh_dns=warn,noq=warn,noq_proto=warn,netwatch=warn,portmapper=warn,swarm_discovery=warn").build();
    android_logger::init_once(
        android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_filter(filtre).with_tag("lazarus"),
    );
    lazarus_core::net::crypto_init();
    std::panic::set_hook(Box::new(|info| log::error!("panic: {info}")));
    if let Some(dir) = app.internal_data_path() {
        platform::init(Dirs::under(dir));
    }
    // Marges système (barres, encoche, clavier) en pixels physiques [haut, droite, bas, gauche].
    let a = app.clone();
    insets::set_provider(move || system_insets(&a).unwrap_or([0.0; 4]));
    let a = app.clone();
    sysprefs::set_provider(move || system_prefs(&a).unwrap_or(sysprefs::Prefs { font_scale: 1.0, dark: None, high_contrast: false }));
    let (lire, ecrire) = (app.clone(), app.clone());
    clipboard::set_provider(
        move || clipboard_get(&lire),
        move |t| {
            clipboard_set(&ecrire, t);
        },
    );
    let a = app.clone();
    clavier::set_provider(move |o| {
        if let Err(e) = saisie::ordonner(&a, o) {
            log::warn!("clavier : {e}");
        }
    });
    let a = app.clone();
    fichiers::set_provider(move |quoi| saisie::choisir(&a, quoi));
    let a = app.clone();
    platform::set_garde(move |code| {
        if let Err(e) = saisie::garder(&a, code) {
            log::warn!("liaison : {e}");
        }
    });
    let a = app.clone();
    platform::set_garde_micro(move |oui| {
        if let Err(e) = saisie::garder_micro(&a, oui) {
            log::warn!("appel : {e}");
        }
    });
    let a = app.clone();
    lazarus_appel::set_micro(move || saisie::micro_permis(&a));
    platform::set_page_web(web::Hote(app.clone()));
    platform::set_coffre(web::Hote(app.clone()));
    // Notifications : diffusion interne vers `Notif` (récepteur non exporté).
    let a = app.clone();
    notify::set_notifier(move |titre, texte| {
        if broadcast(&a, "fr.lazarus.app.NOTIFIER", &[("titre", titre), ("texte", texte)], &[("sonne", texte == notify::APPEL)]).is_err() {
            log::warn!("notification : envoi impossible");
        }
    });
    // Mise à jour : téléchargement par `DownloadManager`, puis installeur système, qui refuse un APK d'une autre signature.
    let a = app.clone();
    lazarus_ui::maj::set_installeur(move |url, rappel| {
        let a = a.clone();
        std::thread::spawn(move || maj::installer(&a, &url, &*rappel));
    });
    if demander_permission_notifications(&app).is_err() {
        log::warn!("permission des notifications : demande impossible");
    }
    // `am start … --es demo 1` : conversations factices, rien n'est enregistré.
    let demo = launch_extra(&app, "demo").is_some();
    if let Err(e) = lancer(app, demo) {
        log::error!("démarrage : {e}");
    }
}

fn lancer(app: AndroidApp, demo: bool) -> Result<(), Box<dyn std::error::Error>> {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let handle = rt.handle().clone();
    let base = if demo { Base::memoire()? } else { Base::ouvrir(&lazarus_core::dossiers::donnees()?.join("lazarus.db"))? };
    eframe::run_native(
        "Lazarus",
        eframe::NativeOptions { android_app: Some(app), ..Default::default() },
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            saisie::brancher(ctx.clone());
            let mut hub = Hub::new(base, Arc::new(move || ctx.request_repaint()))?;
            if demo {
                lazarus_reseaux::demonstration(&mut hub, &handle);
            } else {
                let d = lazarus_core::dossiers::donnees()?;
                lazarus_reseaux::brancher(&mut hub, &d, &handle)?;
                lazarus_reseaux::synchroniser(&mut hub, &d, &handle)?;
            }
            Ok(Box::new(App::new(hub, handle)))
        }),
    )?;
    Ok(())
}

/// `Configuration.fontScale` et `uiMode` (bits 0x30 : 0x20 = nuit, 0x10 = jour).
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
        // `activity_as_ptr` est une référence globale : ne pas la libérer en fin de portée.
        let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
        let t = env.call_method(&*activity, jni::jni_str!("marges"), jni::jni_sig!("()[I"), &[])?.l()?;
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

/// Broadcast explicite (paquet de l'app) avec des extras texte et booléens, reçu par un récepteur non exporté.
fn broadcast(app: &AndroidApp, action: &str, textes: &[(&str, &str)], bools: &[(&str, bool)]) -> jni::errors::Result<()> {
    use jni::objects::{JObject, JString, JValue};
    use std::mem::ManuallyDrop;
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
        let act = JString::from_str(env, action)?;
        let intent =
            env.new_object(jni::jni_str!("android/content/Intent"), jni::jni_sig!("(Ljava/lang/String;)V"), &[JValue::Object(&act)])?;
        // Intent explicite : le récepteur n'a pas de filtre, un paquet seul ne suffirait pas à le trouver.
        let pkg = JString::from_str(env, "fr.lazarus.app")?;
        let classe = JString::from_str(env, "fr.lazarus.app.Notif")?;
        env.call_method(
            &intent,
            jni::jni_str!("setClassName"),
            jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;"),
            &[JValue::Object(&pkg), JValue::Object(&classe)],
        )?;
        for (k, v) in textes {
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

/// Android 13+ : demande la permission d'afficher des notifications (sans effet avant, ou si déjà accordée / refusée
/// définitivement : le système ne remontre pas la boîte de dialogue).
fn demander_permission_notifications(app: &AndroidApp) -> jni::errors::Result<()> {
    use jni::objects::{JObject, JObjectArray, JString, JValue};
    use std::mem::ManuallyDrop;
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
        let perm = JString::from_str(env, "android.permission.POST_NOTIFICATIONS")?;
        // checkSelfPermission : 0 = accordée.
        let etat = env
            .call_method(
                &*activity,
                jni::jni_str!("checkSelfPermission"),
                jni::jni_sig!("(Ljava/lang/String;)I"),
                &[JValue::Object(&perm)],
            )?
            .i()?;
        if etat == 0 {
            return Ok(());
        }
        let vide = JString::from_str(env, "")?;
        let tableau = JObjectArray::<JString>::new(env, 1, &vide)?;
        tableau.set_element(env, 0, &perm)?;
        env.call_method(
            &*activity,
            jni::jni_str!("requestPermissions"),
            jni::jni_sig!("([Ljava/lang/String;I)V"),
            &[JValue::Object(&tableau), JValue::Int(7)],
        )?;
        Ok(())
    })
}

/// Lit un extra texte (`--es clé valeur`) de l'intent de lancement.
fn launch_extra(app: &AndroidApp, cle: &str) -> Option<String> {
    use jni::objects::{JObject, JString, JValue};
    use std::mem::ManuallyDrop;
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
    vm.attach_current_thread(|env| -> jni::errors::Result<Option<String>> {
        let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
        let intent = env.call_method(&*activity, jni::jni_str!("getIntent"), jni::jni_sig!("()Landroid/content/Intent;"), &[])?.l()?;
        if intent.is_null() {
            return Ok(None);
        }
        let key = JString::from_str(env, cle)?;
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

/// Texte du presse-papiers (`ClipData.Item.coerceToText`).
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
    .map_err(|e| log::warn!("presse-papiers (lecture) : {e}"))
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
    .map_err(|e| log::warn!("presse-papiers (écriture) : {e}"))
    .ok()
}

mod maj {
    use android_activity::AndroidApp;
    use jni::objects::{JObject, JString, JValue};
    use lazarus_ui::maj::Suivi;
    use std::mem::ManuallyDrop;
    use std::time::{Duration, Instant};

    const MIME: &str = "application/vnd.android.package-archive";
    const FICHIER: &str = "lazarus-maj.apk";
    // Constantes de `DownloadManager` / `Intent` (évite des lectures de champs statiques).
    const STATUT_REUSSI: i32 = 8;
    const STATUT_ECHEC: i32 = 16;
    const VISIBLE_ET_TERMINE: i32 = 1;
    const FLAG_LECTURE_URI: i32 = 0x0000_0001;
    const FLAG_NOUVELLE_TACHE: i32 = 0x1000_0000;
    const DELAI_MAX: Duration = Duration::from_secs(30 * 60);

    fn vm(app: &AndroidApp) -> jni::JavaVM {
        unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) }
    }

    fn activite<'a>(env: &mut jni::Env<'a>, app: &AndroidApp) -> ManuallyDrop<JObject<'a>> {
        // Référence globale détenue par android-activity : ne pas la libérer.
        ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) })
    }

    fn gestionnaire<'a>(env: &mut jni::Env<'a>, app: &AndroidApp) -> jni::errors::Result<JObject<'a>> {
        let activity = activite(env, app);
        let nom = JString::from_str(env, "download")?;
        env.call_method(
            &*activity,
            jni::jni_str!("getSystemService"),
            jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
            &[JValue::Object(&nom)],
        )?
        .l()
    }

    /// Met le téléchargement en file ; renvoie son identifiant.
    fn lancer(app: &AndroidApp, url: &str) -> jni::errors::Result<i64> {
        vm(app).attach_current_thread(|env| -> jni::errors::Result<i64> {
            let activity = activite(env, app);
            let dm = gestionnaire(env, app)?;
            let dossier = JString::from_str(env, "Download")?;
            let nom = JString::from_str(env, FICHIER)?;
            // Supprime l'APK d'une mise à jour précédente (sinon DownloadManager suffixe « -1 »).
            let dir = env
                .call_method(
                    &*activity,
                    jni::jni_str!("getExternalFilesDir"),
                    jni::jni_sig!("(Ljava/lang/String;)Ljava/io/File;"),
                    &[JValue::Object(&dossier)],
                )?
                .l()?;
            if !dir.is_null() {
                let ancien = env.new_object(
                    jni::jni_str!("java/io/File"),
                    jni::jni_sig!("(Ljava/io/File;Ljava/lang/String;)V"),
                    &[JValue::Object(&dir), JValue::Object(&nom)],
                )?;
                env.call_method(&ancien, jni::jni_str!("delete"), jni::jni_sig!("()Z"), &[])?;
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
            let titre = JString::from_str(env, "Mise à jour de Lazarus")?;
            env.call_method(
                &req,
                jni::jni_str!("setTitle"),
                jni::jni_sig!("(Ljava/lang/CharSequence;)Landroid/app/DownloadManager$Request;"),
                &[JValue::Object(&titre)],
            )?;
            env.call_method(
                &req,
                jni::jni_str!("setNotificationVisibility"),
                jni::jni_sig!("(I)Landroid/app/DownloadManager$Request;"),
                &[JValue::Int(VISIBLE_ET_TERMINE)],
            )?;
            env.call_method(
                &req,
                jni::jni_str!("setDestinationInExternalFilesDir"),
                jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Landroid/app/DownloadManager$Request;"),
                &[JValue::Object(&activity), JValue::Object(&dossier), JValue::Object(&nom)],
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

    /// (statut, octets reçus, taille totale ou -1).
    fn statut(app: &AndroidApp, id: i64) -> jni::errors::Result<(i32, i64, i64)> {
        vm(app).attach_current_thread(|env| -> jni::errors::Result<(i32, i64, i64)> {
            let dm = gestionnaire(env, app)?;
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
                return Ok((STATUT_ECHEC, 0, -1));
            }
            let mut r = (STATUT_ECHEC, 0, -1);
            if env.call_method(&c, jni::jni_str!("moveToFirst"), jni::jni_sig!("()Z"), &[])?.z()? {
                let col = |env: &mut jni::Env, nom: &str| -> jni::errors::Result<i32> {
                    let n = JString::from_str(env, nom)?;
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

    /// Ouvre l'installeur système sur le fichier téléchargé.
    fn ouvrir_installeur(app: &AndroidApp, id: i64) -> jni::errors::Result<bool> {
        vm(app).attach_current_thread(|env| -> jni::errors::Result<bool> {
            let activity = activite(env, app);
            let dm = gestionnaire(env, app)?;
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
                &[JValue::Int(FLAG_LECTURE_URI | FLAG_NOUVELLE_TACHE)],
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

    pub fn installer(app: &AndroidApp, url: &str, rappel: &dyn Fn(Suivi)) {
        let id = match lancer(app, url) {
            Ok(id) => id,
            Err(e) => {
                log::warn!("mise à jour : DownloadManager : {e}");
                return rappel(Suivi::Echec("Téléchargement impossible.".into()));
            }
        };
        let debut = Instant::now();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            match statut(app, id) {
                Ok((STATUT_REUSSI, ..)) => break,
                Ok((STATUT_ECHEC, ..)) => {
                    return rappel(Suivi::Echec("Le téléchargement a échoué : vérifiez la connexion et réessayez.".into()));
                }
                Ok((_, recus, total)) => rappel(Suivi::Progres(recus.max(0) as u64, (total > 0).then_some(total as u64))),
                Err(e) => {
                    log::warn!("mise à jour : statut : {e}");
                    return rappel(Suivi::Echec("Suivi du téléchargement impossible.".into()));
                }
            }
            if debut.elapsed() > DELAI_MAX {
                return rappel(Suivi::Echec("Téléchargement trop long : réessayez plus tard.".into()));
            }
        }
        match ouvrir_installeur(app, id) {
            Ok(true) => rappel(Suivi::Lance),
            Ok(false) => rappel(Suivi::Echec("Fichier téléchargé introuvable.".into())),
            Err(e) => {
                log::warn!("mise à jour : installeur : {e}");
                rappel(Suivi::Echec("Impossible d'ouvrir l'installeur Android.".into()));
            }
        }
    }
}

/// Page de connexion et chiffrement par le Keystore : méthodes de `Fenetre.java`.
#[cfg(target_os = "android")]
mod web {
    use super::saisie::avec;
    use android_activity::AndroidApp;
    use jni::objects::{JString, JValue};
    use jni::strings::JNIStr;
    use lazarus_core::platform::{Coffre, PageWeb};

    pub struct Hote(pub AndroidApp);

    impl Hote {
        /// Méthode `String → String`.
        fn texte(&self, methode: &JNIStr, t: &str) -> Option<String> {
            let r = avec(&self.0, |env, a| {
                let t = JString::from_str(env, t)?;
                let sig = jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/String;");
                let r = env.call_method(a, methode, sig, &[JValue::Object(&t)])?.l()?;
                if r.is_null() { Ok(None) } else { env.cast_local::<JString>(r)?.try_to_string(env).map(Some) }
            });
            r.unwrap_or_else(|e| {
                log::warn!("page web : {e}");
                None
            })
        }
    }

    impl PageWeb for Hote {
        fn ouvrir(&self, url: &str) {
            let r = avec(&self.0, |env, a| {
                let u = JString::from_str(env, url)?;
                env.call_method(a, jni::jni_str!("webOuvrir"), jni::jni_sig!("(Ljava/lang/String;)V"), &[JValue::Object(&u)]).map(|_| ())
            });
            if let Err(e) = r {
                log::warn!("page web : {e}");
            }
        }

        fn fermee(&self) -> bool {
            avec(&self.0, |env, a| env.call_method(a, jni::jni_str!("webFermee"), jni::jni_sig!("()Z"), &[])?.z()).unwrap_or(true)
        }

        fn adresse(&self) -> String {
            let r = avec(&self.0, |env, a| {
                let r = env.call_method(a, jni::jni_str!("webAdresse"), jni::jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
                env.cast_local::<JString>(r)?.try_to_string(env)
            });
            r.unwrap_or_default()
        }

        fn cookies(&self, url: &str) -> String {
            self.texte(jni::jni_str!("webCookies"), url).unwrap_or_default()
        }

        fn evaluer(&self, js: &str) -> Option<String> {
            self.texte(jni::jni_str!("webEvaluer"), js)
        }

        fn fermer(&self) {
            let _ = avec(&self.0, |env, a| env.call_method(a, jni::jni_str!("webFermer"), jni::jni_sig!("()V"), &[]).map(|_| ()));
        }
    }

    impl Coffre for Hote {
        fn sceller(&self, clair: &str) -> Option<String> {
            self.texte(jni::jni_str!("sceller"), clair)
        }

        fn ouvrir(&self, scelle: &str) -> Option<String> {
            self.texte(jni::jni_str!("desceller"), scelle)
        }
    }
}

/// Échanges avec `Fenetre.java` : champ de texte du clavier, galerie.
mod saisie {
    use android_activity::AndroidApp;
    use eframe::egui;
    use jni::EnvUnowned;
    use jni::objects::{JClass, JObject, JString, JValue};
    use jni::sys::jint;
    use lazarus_ui::clavier::{self, Ordre, rang, utf16};
    use lazarus_ui::fichiers::Quoi;
    use std::mem::ManuallyDrop;
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock, PoisonError, mpsc};

    type Choix = Option<Result<PathBuf, String>>;
    static CTX: OnceLock<egui::Context> = OnceLock::new();
    static CHOIX: Mutex<Option<mpsc::Sender<Choix>>> = Mutex::new(None);
    static MICRO: Mutex<Option<mpsc::Sender<bool>>> = Mutex::new(None);

    pub fn brancher(ctx: egui::Context) {
        let _ = CTX.set(ctx);
    }

    fn redessiner() {
        if let Some(c) = CTX.get() {
            c.request_repaint();
        }
    }

    pub fn avec<T>(app: &AndroidApp, f: impl FnOnce(&mut jni::Env, &JObject) -> jni::errors::Result<T>) -> jni::errors::Result<T> {
        let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
        vm.attach_current_thread(|env| {
            // Référence globale détenue par android-activity : ne pas la libérer.
            let activity = ManuallyDrop::new(unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) });
            f(env, &activity)
        })
    }

    pub fn ordonner(app: &AndroidApp, o: Ordre<'_>) -> jni::errors::Result<()> {
        avec(app, |env, a| {
            match o {
                Ordre::Montrer => env.call_method(a, jni::jni_str!("montrerClavier"), jni::jni_sig!("()V"), &[])?,
                Ordre::Cacher => env.call_method(a, jni::jni_str!("cacherClavier"), jni::jni_sig!("()V"), &[])?,
                Ordre::Ecrire { epoque, etat, genre, montrer } => {
                    let t = JString::from_str(env, &etat.texte)?;
                    let pos = |n| JValue::Int(utf16(&etat.texte, n) as i32);
                    env.call_method(
                        a,
                        jni::jni_str!("ecrire"),
                        jni::jni_sig!("(ILjava/lang/String;IIIZ)V"),
                        &[
                            JValue::Int(epoque),
                            JValue::Object(&t),
                            pos(etat.debut),
                            pos(etat.fin),
                            JValue::Int(genre as i32),
                            JValue::Bool(montrer),
                        ],
                    )?
                }
            };
            Ok(())
        })
    }

    pub fn garder(app: &AndroidApp, code: Option<&str>) -> jni::errors::Result<()> {
        avec(app, |env, a| {
            let code = match code {
                Some(c) => JString::from_str(env, c)?.into(),
                None => JObject::null(),
            };
            env.call_method(a, jni::jni_str!("garder"), jni::jni_sig!("(Ljava/lang/String;)V"), &[JValue::Object(&code)]).map(|_| ())
        })
    }

    pub fn garder_micro(app: &AndroidApp, oui: bool) -> jni::errors::Result<()> {
        avec(app, |env, a| env.call_method(a, jni::jni_str!("garderMicro"), jni::jni_sig!("(Z)V"), &[JValue::Bool(oui)]).map(|_| ()))
    }

    /// Attend la réponse de l'utilisateur s'il faut lui demander le micro.
    pub fn micro_permis(app: &AndroidApp) -> bool {
        let (tx, rx) = mpsc::channel();
        *MICRO.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        match avec(app, |env, a| env.call_method(a, jni::jni_str!("demanderMicro"), jni::jni_sig!("()Z"), &[])?.z()) {
            Ok(true) => true,
            // Au-delà d'une minute, l'appel n'a plus lieu d'être.
            Ok(false) => rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap_or(false),
            Err(e) => {
                log::warn!("micro : {e}");
                false
            }
        }
    }

    /// Ouvre la galerie, ou les fichiers, et attend la réponse. Un choix resté ouvert est abandonné.
    pub fn choisir(app: &AndroidApp, quoi: Quoi) -> Choix {
        let quoi = match quoi {
            Quoi::Images => 0,
            Quoi::ImagesEtVideos => 1,
            Quoi::Fichier => 2,
        };
        let (tx, rx) = mpsc::channel();
        *CHOIX.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        let r = avec(app, |env, a| env.call_method(a, jni::jni_str!("choisir"), jni::jni_sig!("(I)V"), &[JValue::Int(quoi)]).map(|_| ()));
        if let Err(e) = r {
            log::warn!("galerie : {e}");
            return Some(Err("La galerie ne s'ouvre pas.".into()));
        }
        rx.recv().ok().flatten()
    }

    fn texte(env: &mut jni::Env, t: &JString) -> jni::errors::Result<Option<String>> {
        if t.is_null() { Ok(None) } else { t.try_to_string(env).map(Some) }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_saisi(
        mut env: EnvUnowned,
        _: JClass,
        epoque: jint,
        t: JString,
        debut: jint,
        fin: jint,
    ) {
        env.with_env(|env| -> jni::errors::Result<()> {
            if let Some(t) = texte(env, &t)? {
                let (a, b) = (rang(&t, debut.max(0) as usize), rang(&t, fin.max(0) as usize));
                clavier::saisi(epoque, t, a.min(b), a.max(b));
                redessiner();
            }
            Ok(())
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_valider(_: EnvUnowned, _: JClass) {
        clavier::valider();
        redessiner();
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_reveil(_: EnvUnowned, _: JClass) {
        redessiner();
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_micro(_: EnvUnowned, _: JClass, permis: jni::sys::jboolean) {
        if let Some(tx) = MICRO.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = tx.send(permis);
        }
    }

    fn fichier(env: &mut jni::Env, chemin: &JString, erreur: &JString) -> jni::errors::Result<Choix> {
        Ok(match (texte(env, chemin)?, texte(env, erreur)?) {
            (Some(c), _) => Some(Ok(c.into())),
            (None, Some(e)) => Some(Err(e)),
            _ => None,
        })
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_demande(mut env: EnvUnowned, _: JClass, t: JString) {
        env.with_env(|env| -> jni::errors::Result<()> {
            if let Some(t) = texte(env, &t)? {
                lazarus_ui::fichiers::recevoir_demande(t);
                redessiner();
            }
            Ok(())
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_recu(mut env: EnvUnowned, _: JClass, chemin: JString, erreur: JString) {
        env.with_env(|env| -> jni::errors::Result<()> {
            if let Some(f) = fichier(env, &chemin, &erreur)? {
                lazarus_ui::fichiers::recevoir(f);
                redessiner();
            }
            Ok(())
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_fr_lazarus_app_Fenetre_choisi(mut env: EnvUnowned, _: JClass, chemin: JString, erreur: JString) {
        env.with_env(|env| -> jni::errors::Result<()> {
            let c = fichier(env, &chemin, &erreur)?;
            if let Some(tx) = CHOIX.lock().unwrap_or_else(PoisonError::into_inner).take() {
                let _ = tx.send(c);
            }
            Ok(())
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    }
}
