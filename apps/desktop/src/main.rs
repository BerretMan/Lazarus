use lazarus_core::base::Base;
use lazarus_core::connecteur::{Commande, Connecteur};
use lazarus_core::demo::Demo;
use lazarus_core::hub::Hub;
use lazarus_core::modele::Reseau;
use lazarus_ui::{app::App, notify, sysprefs, ui::theme};
use std::sync::Arc;

type Erreur = Box<dyn std::error::Error>;

fn main() -> Result<(), Erreur> {
    env_logger::init();
    lazarus_core::net::crypto_init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let demo = args.iter().any(|a| a == "--demo");

    // `lazarus --dump` : liste les conversations enregistrées, sans interface ni réseau.
    if args.iter().any(|a| a == "--dump") {
        let b = Base::ouvrir(&lazarus_core::dossiers::donnees()?.join("lazarus.db"))?;
        for c in b.conversations()? {
            println!("{:<10} {:>3} {} | {}", c.cle.reseau.nom(), c.non_lus, c.titre, c.apercu);
        }
        return Ok(());
    }

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let base = if demo { Base::memoire()? } else { Base::ouvrir(&lazarus_core::dossiers::donnees()?.join("lazarus.db"))? };
    notify::set_notifier(|titre, texte| {
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let (titre, texte) = (esc(titre), esc(texte));
        std::thread::spawn(move || {
            let _ = std::process::Command::new("notify-send").args(["--app-name=Lazarus", "--"]).arg(titre).arg(texte).status();
        });
    });
    let handle = rt.handle().clone();
    let vue = eframe::egui::ViewportBuilder::default()
        .with_title("Lazarus")
        .with_app_id("lazarus")
        .with_inner_size([1100.0, 740.0])
        .with_min_inner_size([340.0, 460.0]);
    eframe::run_native(
        "Lazarus",
        eframe::NativeOptions { viewport: vue, ..Default::default() },
        Box::new(move |cc| {
            sysprefs::start_desktop_watch();
            theme::apply(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            let mut hub = Hub::new(base, Arc::new(move || ctx.request_repaint()))?;
            if demo {
                for r in Reseau::TOUS {
                    let d = Demo::new(hub.emetteur(r), handle.clone());
                    d.commander(Commande::Connecter);
                    hub.ajouter(Box::new(d));
                }
            }
            Ok(Box::new(App::new(hub)))
        }),
    )?;
    Ok(())
}
