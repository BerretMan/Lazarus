//! Notifications système fournies par l'hôte (PC : `notify-send` ; Android : `NotificationManager` via JNI).
//! Sans fournisseur, `notifier` ne fait rien : l'appli affiche de toute façon le message dans ses écrans.
use std::sync::OnceLock;

type Notifier = Box<dyn Fn(&str, &str) + Send + Sync>;
static NOTIFIER: OnceLock<Notifier> = OnceLock::new();

/// Installe le fournisseur : reçoit le titre et le texte de la notification.
pub fn set_notifier(f: impl Fn(&str, &str) + Send + Sync + 'static) {
    let _ = NOTIFIER.set(Box::new(f));
}

/// Vrai si l'hôte sait afficher une notification système.
pub fn disponible() -> bool {
    NOTIFIER.get().is_some()
}

/// Texte d'un appel qui sonne. Android ne le montre pas quand l'appli est à l'écran.
pub const APPEL: &str = "Appel vocal entrant";

pub fn notifier(titre: &str, texte: &str) {
    if let Some(f) = NOTIFIER.get() {
        f(titre, texte);
    }
}
