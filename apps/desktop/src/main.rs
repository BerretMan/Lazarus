mod notifications;

use lazarus_core::base::Base;
use lazarus_core::hub::Hub;
use lazarus_ui::{app::App, notify, sysprefs, ui::theme};
use std::sync::Arc;

type Error = Box<dyn std::error::Error>;

fn main() -> Result<(), Error> {
    env_logger::init();
    lazarus_core::net::crypto_init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let demo = args.iter().any(|a| a == "--demo");

    // `lazarus --dump`: lists the stored conversations, without interface or network.
    if args.iter().any(|a| a == "--dump") {
        let b = Base::open(&lazarus_core::folders::data()?.join("lazarus.db"))?;
        for c in b.conversations()? {
            println!("{:<10} {:>3} {} | {}", c.key.network.name(), c.unread, c.title, c.preview);
        }
        return Ok(());
    }

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let base = if demo { Base::in_memory()? } else { Base::open(&lazarus_core::folders::data()?.join("lazarus.db"))? };
    notify::set_notifier(notifications::show);
    let handle = rt.handle().clone();
    let view = eframe::egui::ViewportBuilder::default()
        .with_title("Lazarus")
        .with_app_id("lazarus")
        .with_inner_size([1100.0, 740.0])
        .with_min_inner_size([340.0, 460.0]);
    eframe::run_native(
        "Lazarus",
        eframe::NativeOptions { viewport: view, ..Default::default() },
        Box::new(move |cc| {
            sysprefs::start_desktop_watch();
            theme::apply(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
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
    // An update is waiting: the new program takes this one's place. Never both at once, they would fight over the
    // sessions and the keys.
    if let Some(exe) = lazarus_ui::upgrade::to_restart() {
        rt.shutdown_timeout(std::time::Duration::from_secs(3));
        use std::os::unix::process::CommandExt;
        return Err(std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec().into());
    }
    Ok(())
}
