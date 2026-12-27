//! État de l'application et boucle d'affichage.
use crate::maj::Maj;
use crate::ui::galerie::{But, Galerie, Ordre};
use crate::ui::gifs::{self, Gifs};
use crate::ui::{appareils, appel, comptes, emoji, extensions, fiche, fil, liste, parametres, polices, theme, vocal};
use crate::{clavier, clipboard, fichiers, insets, notify, sysprefs};
use eframe::egui::{self, Margin, RichText};
use lazarus_appel::dictee::{Dictee, Etape};
use lazarus_appel::{Sortie, Telephone};
use lazarus_core::base::{Contact, EtatContact};
use lazarus_core::connecteur::Commande;
use lazarus_core::extensions::{Extensions, Fonction};
use lazarus_core::hub::Hub;
use lazarus_core::invitation;
use lazarus_core::liens::Apercu;
use lazarus_core::modele::{IdConv, Media, Message, Notes, Reseau};
use lazarus_core::personnes::Personne;
use lazarus_core::platform;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

const MOBILE: f32 = 768.0;
const MAX_MESSAGES: u32 = 400;

/// Ce qu'affiche le grand panneau.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Fil,
    Comptes,
    Parametres,
}

pub struct App {
    hub: Hub,
    personnes: Vec<Personne>,
    active: Option<IdConv>,
    messages: Vec<Message>,
    notes: HashMap<String, Notes>,
    invitations: HashMap<String, fil::Invitation>,
    apercus: HashMap<String, Apercu>,
    extensions: Extensions,
    /// Textes des messages ouverts, là où une extension les change.
    affiches: HashMap<String, String>,
    /// Brouillon déjà passé aux extensions, et ce qu'elles en font.
    partira: (String, Option<String>),
    /// Lu par le fil du téléphone : les appels sont activés.
    sonner: Arc<AtomicBool>,
    membres: HashMap<String, (String, Option<String>)>,
    /// Contact Lazarus de la conversation ouverte.
    contact: Option<Contact>,
    fiche: bool,
    /// Lus quand la fiche est ouverte.
    presents: fiche::Presents,
    /// Compte cherché dans la fiche, pour le regrouper.
    recherche: String,
    bloquer: bool,
    brouillon: String,
    /// Image prête à partir avec le prochain message.
    piece: Option<Media>,
    /// Message vocal en cours d'enregistrement ; vrai : l'envoyer dès qu'il est prêt.
    dictee: Option<(Dictee, bool)>,
    /// Message en cours de modification : la saisie contient son texte, le brouillon attend dans la base.
    modifie: Option<String>,
    galerie: Galerie,
    filtre: liste::Filtre,
    gifs: Gifs,
    /// Rang dans `parametres::APPARENCES`.
    apparence: usize,
    comptes: comptes::Comptes,
    parametres: parametres::Parametres,
    page: Page,
    maj: Maj,
    telephone: Telephone,
    /// Ce que le téléphone laisse à l'interface.
    appels: mpsc::Receiver<Sortie>,
    /// Nom de chaque contact Lazarus, pour les notifications d'appel.
    noms: Arc<Mutex<HashMap<String, String>>>,
    avis: Option<(String, f64)>,
    focus_saisie: bool,
    // Suivi du système
    marges: ([f32; 4], f64),
    prefs_vues: Option<f64>,
    style_mobile: Option<bool>,
    champ: Option<(egui::Id, f64)>,
    a_coller: Option<String>,
    #[cfg(not(target_os = "android"))]
    v_connu: bool,
}

fn nom_contact(noms: &Mutex<HashMap<String, String>>, id: &str) -> String {
    noms.lock().unwrap_or_else(PoisonError::into_inner).get(id).cloned().unwrap_or_else(|| "Contact Lazarus".into())
}

type Appels = (Telephone, mpsc::Receiver<Sortie>, Arc<Mutex<HashMap<String, String>>>, Arc<AtomicBool>);

/// Les messages aux contacts et les notifications partent du fil du téléphone : la fenêtre peut être masquée.
fn telephone(hub: &Hub, rt: tokio::runtime::Handle, deformer: bool, sonner: bool) -> Appels {
    let (tx, rx) = mpsc::channel();
    let noms = Arc::<Mutex<HashMap<String, String>>>::default();
    let (n, commander) = (noms.clone(), hub.commandeur(Reseau::Lazarus));
    let t = Telephone::new(rt, hub.reveil(), deformer, move |s| match s {
        Sortie::Signal { conv, signal } => {
            if let Some(f) = &commander {
                f(Commande::Signaler { conv, signal });
            }
        }
        Sortie::Sonne { conv } => notify::notifier(&nom_contact(&n, &conv), notify::APPEL),
        Sortie::Manque { conv } => notify::notifier(&nom_contact(&n, &conv), "Appel manqué"),
        Sortie::Micro(oui) => platform::garder_micro(oui),
        s => drop(tx.send(s)),
    });
    let standard = t.clone();
    let sonner = Arc::new(AtomicBool::new(sonner));
    let actif = sonner.clone();
    hub.ecouter_appels(move |n| {
        if actif.load(Relaxed) {
            standard.recevoir(n);
        }
    });
    (t, rx, noms, sonner)
}

impl App {
    /// `rt` : pour les mises à jour ; le reste du réseau appartient aux connecteurs.
    pub fn new(hub: Hub, rt: tokio::runtime::Handle) -> Self {
        let lu = |c: &str| hub.base().reglage(c).ok().flatten().unwrap_or_default();
        let (cle, th, app, sorte) = (Some(lu(gifs::CLE)), lu(parametres::THEME), lu(parametres::APPARENCE), lu(liste::SORTE));
        let extensions = Extensions::charger(hub.base()).unwrap_or_else(|e| {
            log::error!("extensions : {e}");
            Extensions::default()
        });
        let (telephone, appels, noms, sonner) = telephone(&hub, rt.clone(), lu(appel::DEFORMER) == "oui", extensions.a(Fonction::Appels));
        let mut a = Self {
            extensions,
            affiches: HashMap::new(),
            partira: Default::default(),
            sonner,
            telephone,
            appels,
            noms,
            galerie: Galerie::new(hub.medias().clone()),
            piece: None,
            dictee: None,
            hub,
            personnes: vec![],
            active: None,
            messages: vec![],
            notes: HashMap::new(),
            invitations: HashMap::new(),
            apercus: HashMap::new(),
            membres: HashMap::new(),
            modifie: None,
            contact: None,
            fiche: false,
            presents: HashMap::new(),
            recherche: String::new(),
            bloquer: false,
            brouillon: String::new(),
            filtre: Default::default(),
            gifs: Gifs::new(rt.clone(), cle),
            apparence: 0,
            comptes: Default::default(),
            parametres: Default::default(),
            page: Page::Fil,
            maj: Maj::new(rt),
            avis: None,
            focus_saisie: false,
            marges: ([0.0; 4], -10.0),
            prefs_vues: None,
            style_mobile: None,
            champ: None,
            a_coller: None,
            #[cfg(not(target_os = "android"))]
            v_connu: false,
        };
        a.filtre.sorte = liste::Sorte::depuis_cle(&sorte);
        a.apparence = parametres::APPARENCES.iter().position(|x| x.0 == app).unwrap_or(0);
        theme::set_theme(theme::THEMES.iter().position(|t| t.nom == th).unwrap_or(0));
        let r = a.hub.relever();
        a.suivre_liaisons(&r.etats);
        let r = a.hub.base().reglage("emojis");
        emoji::charger(a.signaler(r));
        a.recharger();
        if a.personnes.is_empty() {
            a.page = Page::Comptes;
        }
        a
    }

    fn signaler<T: Default>(&mut self, r: Result<T, impl std::fmt::Display>) -> T {
        r.unwrap_or_else(|e| {
            log::error!("base locale : {e}");
            self.avis = Some(("Erreur de la base locale".into(), 0.0));
            T::default()
        })
    }

    fn recharger(&mut self) {
        let l = self.hub.base().personnes();
        self.personnes = self.signaler(l);
        let lazarus = self.personnes.iter().flat_map(|p| &p.comptes).filter(|c| c.cle.reseau == Reseau::Lazarus);
        *self.noms.lock().unwrap_or_else(PoisonError::into_inner) = lazarus.map(|c| (c.cle.id.clone(), c.titre.clone())).collect();
        if let Some(c) = &self.active {
            let m = self.hub.base().messages(c, MAX_MESSAGES);
            let n = self.hub.base().notes(c);
            let p = self.hub.base().apercus(c);
            let g = self.hub.base().membres(c);
            self.messages = self.signaler(m);
            self.notes = self.signaler(n);
            self.apercus = self.signaler(p);
            self.membres = self.signaler(g);
            self.invitations = self.lire_invitations();
            self.affiches.clear();
            for m in self.messages.iter().filter(|m| !self.invitations.contains_key(&m.id)) {
                if let Some(t) = self.extensions.a_l_affichage(&m.texte) {
                    self.affiches.insert(m.id.clone(), t);
                }
            }
            self.presents.clear();
            let qui = self.personnes.iter().find(|p| self.fiche && self.active.as_ref().is_some_and(|c| p.a(c)));
            for c in qui.into_iter().flat_map(|p| p.comptes.iter().map(|c| c.cle.clone())).collect::<Vec<_>>() {
                let l = self.hub.base().participants(&c);
                let l = self.signaler(l);
                self.presents.insert(c, l);
            }
            if let Some(c) = self.active.clone().filter(|c| c.reseau.chiffre()) {
                let k = self.hub.base().contact(&c.id);
                self.contact = self.signaler(k);
            }
        }
    }

    /// Seulement dans une conversation à deux : dans un groupe, on ne saurait pas à qui répondre.
    fn lire_invitations(&mut self) -> HashMap<String, fil::Invitation> {
        let groupe = |c: &IdConv| self.personnes.iter().any(|p| p.a(c) && p.comptes[0].groupe);
        if self.active.as_ref().is_none_or(|c| c.reseau.chiffre() || groupe(c)) {
            return HashMap::new();
        }
        let mut l = HashMap::new();
        for m in &self.messages {
            let Some((t, texte)) = invitation::extraire(&m.texte) else { continue };
            let connu = self.hub.base().contact(&t.contact()).ok().flatten().is_some_and(|k| k.etat == EtatContact::Accepte);
            l.insert(m.id.clone(), fil::Invitation { ticket: t.ecrire(), nom: t.nom, texte, connu });
        }
        l
    }

    fn suivre_liaisons(&mut self, l: &[Reseau]) {
        for r in l {
            self.galerie.liaison(*r, &self.hub.etat(*r));
        }
    }

    fn retirer_piece(&mut self) {
        if let Some(f) = self.piece.take().and_then(|p| p.fichier) {
            self.hub.medias().supprimer(&f);
        }
    }

    fn dicter(&mut self, ctx: &egui::Context, g: vocal::Geste) {
        match g {
            vocal::Geste::Commencer => {
                self.galerie.vocaux.taire();
                self.gifs.quitter();
                emoji::fermer(ctx);
                emoji::quitter_champ(ctx);
                let ctx = ctx.clone();
                self.dictee = Some((Dictee::commencer(move || ctx.request_repaint()), false));
            }
            vocal::Geste::Annuler => self.dictee = None,
            vocal::Geste::Arreter | vocal::Geste::Envoyer => {
                if let Some((d, envoyer)) = &mut self.dictee {
                    *envoyer = g == vocal::Geste::Envoyer;
                    d.finir();
                }
            }
        }
    }

    fn suivre_dictee(&mut self, ctx: &egui::Context) {
        let en_ligne = self.telephone.vue().is_some_and(|v| v.etape != lazarus_appel::Etape::Sonne);
        if en_ligne {
            self.galerie.vocaux.taire();
        }
        let Some((d, envoyer)) = &self.dictee else { return };
        // Le micro l'entendrait.
        self.galerie.vocaux.taire();
        let etape = d.etape();
        // Android coupe le micro d'une appli qui n'est plus devant : la suite serait muette.
        let parti = cfg!(target_os = "android") && ctx.input(|i| i.viewport().focused == Some(false));
        if etape == Etape::Enregistre && (en_ligne || parti || self.page != Page::Fil || self.fiche) {
            d.finir();
        }
        let envoyer = *envoyer;
        match etape {
            Etape::Attente | Etape::Enregistre => return,
            Etape::Echec(t) => self.avis = Some((t, 0.0)),
            Etape::Fini(_, ms) if ms < 500 => self.avis = Some(("Trop court : rien n'a été envoyé.".into(), 0.0)),
            Etape::Fini(o, ms) => {
                if let Some(c) = self.active.clone() {
                    let r = self.hub.medias().ranger(c.reseau, &o);
                    if let Some(f) = self.signaler(r.map(Some)) {
                        let k = Media::vocal(f, ms);
                        if envoyer {
                            let r = self.hub.envoyer_media(&c, "", Some(k));
                            self.signaler(r);
                            self.recharger();
                        } else {
                            self.finir_modification();
                            self.retirer_piece();
                            self.piece = Some(k);
                        }
                    }
                }
            }
        }
        self.dictee = None;
    }

    /// Images choisies, déposées ou collées ; demandes de téléchargement vers les réseaux.
    fn suivre_images(&mut self, ctx: &egui::Context) {
        self.galerie.relever(ctx);
        if let Some(p) = self.gifs.relever(ctx) {
            self.galerie.poser(p);
        }
        for (but, p) in self.galerie.pieces() {
            let reseau = match (but, &self.active) {
                (But::Profil, _) => Reseau::Lazarus,
                (But::Message, Some(c)) => c.reseau,
                (But::Message, None) => continue,
            };
            let (p, nom) = match p.and_then(|p| self.hub.medias().ranger(reseau, &p.octets).map(|n| (p, n)).map_err(|e| e.to_string())) {
                Ok(x) => x,
                Err(e) => {
                    self.avis = Some((e, 0.0));
                    continue;
                }
            };
            match but {
                But::Message => {
                    self.finir_modification();
                    self.retirer_piece();
                    let (genre, largeur, hauteur) = (p.genre, p.largeur, p.hauteur);
                    self.piece = Some(Media { genre, largeur, hauteur, reference: String::new(), fichier: Some(nom) });
                    self.focus_saisie = true;
                }
                But::Profil => self.changer_photo(Some(nom)),
            }
        }
        if let Some(t) = fichiers::demande() {
            if self.hub.lire_demande(&t) {
                // C'est là que le code se tape.
                self.page = Page::Parametres;
            } else {
                self.avis = Some(("Demande illisible ou expirée. Créez-en une nouvelle.".into(), 0.0));
            }
        }
        for f in fichiers::recus() {
            self.galerie.recevoir(ctx, f, self.active.is_some() && self.page == Page::Fil);
        }
        for f in ctx.input(|i| i.raw.dropped_files.clone()).into_iter().filter_map(|f| f.path) {
            if self.active.is_some() && self.page == Page::Fil {
                self.galerie.deposer(ctx, But::Message, f);
            }
        }
        // egui ne transmet que le texte collé, et avale l'appui sur V de Ctrl+V. Un V relâché sans appui connu
        // ni texte collé est donc un collage d'image, même si Ctrl a été relâché en premier.
        #[cfg(not(target_os = "android"))]
        for e in ctx.input(|i| i.raw.events.clone()) {
            match e {
                egui::Event::Paste(_) | egui::Event::Key { key: egui::Key::V, pressed: true, .. } => self.v_connu = true,
                egui::Event::Key { key: egui::Key::V, pressed: false, .. } => {
                    let connu = std::mem::take(&mut self.v_connu);
                    if !connu && self.active.is_some() && self.page == Page::Fil {
                        self.galerie.coller(ctx);
                    }
                }
                _ => {}
            }
        }
        for o in std::mem::take(&mut self.galerie.ordres) {
            match o {
                Ordre::Connecteur(r, c) => self.hub.commander(r, c),
                Ordre::Lien { conv, id, url, film } => self.hub.demander_lien(&conv, &id, &url, film),
            }
        }
        if let Some(t) = self.galerie.avis.take() {
            self.avis = Some((t, 0.0));
        }
    }

    fn changer_photo(&mut self, nom: Option<String>) {
        let avant = self.hub.base().reglage(comptes::MA_PHOTO);
        if let Some(f) = self.signaler(avant).filter(|f| !f.is_empty()) {
            self.hub.medias().supprimer(&f);
        }
        let r = self.hub.base().regler(comptes::MA_PHOTO, nom.as_deref().unwrap_or_default());
        self.signaler(r);
        self.hub.commander(Reseau::Lazarus, Commande::MaPhoto(nom));
    }

    /// Rend à la saisie le brouillon d'avant la modification.
    fn finir_modification(&mut self) {
        if self.modifie.take().is_some()
            && let Some(c) = &self.active
        {
            let b = self.hub.base().brouillon(c);
            self.brouillon = self.signaler(b);
        }
    }

    fn garder_brouillon(&mut self) {
        if let Some(c) = self.active.as_ref().filter(|_| self.modifie.is_none()) {
            let r = self.hub.base().garder_brouillon(c, &self.brouillon);
            self.signaler(r);
        }
    }

    fn choisir(&mut self, c: Option<IdConv>) {
        self.garder_brouillon();
        self.modifie = None;
        // Le micro ne reste jamais ouvert hors de l'écran où l'on enregistre.
        self.dictee = None;
        self.retirer_piece();
        self.avis = None;
        self.page = Page::Fil;
        self.messages.clear();
        self.brouillon.clear();
        self.recherche.clear();
        (self.contact, self.fiche, self.bloquer) = (None, false, false);
        self.galerie.quitter();
        self.gifs.quitter();
        self.active = c;
        if let Some(c) = self.active.clone() {
            let (o, b) = (self.hub.ouvrir(&c), self.hub.base().brouillon(&c));
            self.signaler(o);
            self.brouillon = self.signaler(b);
            // Sur téléphone, ouvrir une conversation ne doit pas faire surgir le clavier.
            self.focus_saisie = self.style_mobile != Some(true);
        }
        self.recharger();
    }

    fn relever(&mut self, ctx: &egui::Context) {
        let r = self.hub.relever();
        self.suivre_liaisons(&r.etats);
        for (c, id) in r.medias_echec {
            self.galerie.echec(c, id);
        }
        let devant = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        for m in &r.nouveaux {
            if devant && self.active.as_ref() == Some(&m.conv) && self.page == Page::Fil {
                let l = self.hub.lire(&m.conv);
                self.signaler(l);
            } else {
                let texte = m.media.as_ref().filter(|_| m.texte.is_empty()).map_or(m.texte.as_str(), |k| k.genre.nom());
                notify::notifier(if m.auteur.is_empty() { m.conv.reseau.nom() } else { &m.auteur }, texte);
            }
        }
        // Avant l'avis : changer de conversation efface celui qui est affiché.
        if r.ouvrir.is_some() {
            self.choisir(r.ouvrir);
        }
        if let Some((res, t)) = r.avis.last() {
            self.avis = Some((format!("{} : {t}", res.nom()), 0.0));
        }
        if let Some(t) = r.synchro.last() {
            self.avis = Some((t.clone(), 0.0));
        }
        if r.change {
            self.recharger();
        }
    }

    fn deformer(&mut self, oui: bool) {
        self.telephone.deformer(oui);
        let r = self.hub.base().regler(appel::DEFORMER, if oui { "oui" } else { "" });
        self.signaler(r);
    }

    /// Range les appels finis dans leur conversation.
    fn suivre_appels(&mut self) {
        let l: Vec<Sortie> = self.appels.try_iter().collect();
        for s in l {
            match s {
                Sortie::Trace { conv, id, moi, texte, date, manque } => {
                    let r = self.hub.noter_appel(&IdConv::new(Reseau::Lazarus, conv), &id, moi, &texte, date, manque);
                    self.signaler(r);
                    self.recharger();
                }
                Sortie::Avis(t) => self.avis = Some((t.into(), 0.0)),
                _ => {}
            }
        }
    }

    fn agir_appel(&mut self, a: appel::Action) {
        match a {
            appel::Action::Repondre => self.telephone.repondre(),
            appel::Action::Raccrocher => self.telephone.raccrocher(),
            appel::Action::Muet(oui) => self.telephone.couper_micro(oui),
            appel::Action::Deformer(oui) => self.deformer(oui),
            appel::Action::Montrer(conv) => self.choisir(Some(IdConv::new(Reseau::Lazarus, conv))),
        }
    }

    /// Apparence, taille du texte et cibles tactiles suivent le système.
    fn suivre_systeme(&mut self, ctx: &egui::Context, mobile: bool) {
        let t = ctx.input(|i| i.time);
        let mut refaire = self.style_mobile != Some(mobile);
        if self.prefs_vues.is_none_or(|p| t - p > 2.0) {
            self.prefs_vues = Some(t);
            let p = sysprefs::current();
            // `LAZARUS_THEME` sert aux essais : il passe avant le réglage.
            let choix = [None, Some(true), Some(false)][self.apparence].filter(|_| std::env::var_os("LAZARUS_THEME").is_none());
            refaire |= theme::set_appearance(choix.unwrap_or(!p.dark.unwrap_or(true)), p.high_contrast);
            if clipboard::native() {
                ctx.set_zoom_factor(p.font_scale.clamp(0.8, 2.0));
            }
        }
        if refaire {
            theme::restyle(ctx, mobile);
            ctx.options_mut(|o| o.input_options.max_click_duration = fil::APPUI_LONG);
            ctx.global_style_mut(|s| s.spacing.interact_size.y = if mobile { 44.0 } else { 28.0 });
            self.style_mobile = Some(mobile);
            ctx.request_repaint();
        }
    }

    /// Android : le menu « Coller » du système n'existe pas ici. Un appui long dans un champ montre cette pastille.
    fn presse_papiers(&mut self, ctx: &egui::Context) {
        if !clipboard::native() {
            return;
        }
        let copies: Vec<String> = ctx.output(|o| {
            o.commands.iter().filter_map(|c| if let egui::OutputCommand::CopyText(t) = c { Some(t.clone()) } else { None }).collect()
        });
        copies.iter().for_each(|t| clipboard::set(t));
        let t = ctx.input(|i| i.time);
        if clavier::appui_long()
            && let Some(id) = ctx.memory(|m| m.focused())
        {
            self.champ = Some((id, t));
        }
        let Some((id, vu)) = self.champ else { return };
        if t - vu > 4.0 {
            self.champ = None;
            return;
        }
        let rep = egui::Area::new(egui::Id::new("coller"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, [-14.0, -72.0])
            .show(ctx, |ui| {
                let b = egui::Button::new(RichText::new("Coller").font(theme::bold(14.0)).color(theme::ON_FILL()));
                ui.add(b.fill(theme::ACCENT()).corner_radius(22).min_size(egui::vec2(110.0, 44.0)))
            })
            .inner;
        if rep.contains_pointer() && ctx.input(|i| i.pointer.any_pressed()) {
            self.a_coller = clipboard::get();
            ctx.memory_mut(|m| m.request_focus(id));
            self.champ = None;
            ctx.request_repaint();
        }
    }

    fn panneau_liste(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Lazarus").font(theme::bold(20.0)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                for (p, nom) in [(Page::Parametres, "Paramètres"), (Page::Comptes, "Comptes")] {
                    if ui.selectable_label(self.page == p, nom).clicked() {
                        self.basculer(p);
                    }
                }
            });
        });
        if let Some(a) = parametres::bandeau(ui, &self.maj) {
            self.agir_maj(ui.ctx(), a);
        }
        if let Some(a) = self.parametres.appareils.bandeau(ui, &self.hub) {
            self.agir_appareils(a);
        }
        // Un filtre sans conversation ne mènerait à rien.
        let mut reseaux = self.hub.reseaux();
        reseaux.retain(|r| self.personnes.iter().flat_map(|p| &p.comptes).any(|c| c.cle.reseau == *r));
        let sorte = self.filtre.sorte;
        let choix = liste::afficher(ui, &mut self.filtre, &reseaux, &self.personnes, self.active.as_ref(), &mut self.galerie);
        if self.filtre.sorte != sorte {
            let r = self.hub.base().regler(liste::SORTE, self.filtre.sorte.cle());
            self.signaler(r);
        }
        if choix.is_some() {
            self.choisir(choix);
        }
    }

    fn basculer(&mut self, p: Page) {
        self.page = if self.page == p { Page::Fil } else { p };
    }

    fn agir_maj(&mut self, ctx: &egui::Context, a: parametres::Action) {
        match a {
            parametres::Action::Appareils(a) => self.agir_appareils(a),
            parametres::Action::Extensions(a) => self.agir_extensions(ctx, a),
            parametres::Action::Theme(i) => {
                theme::set_theme(i);
                let r = self.hub.base().regler(parametres::THEME, theme::THEMES[i].nom);
                self.signaler(r);
                // Refait les styles dès la prochaine image.
                self.style_mobile = None;
                ctx.request_repaint();
            }
            parametres::Action::Apparence(i) => {
                self.apparence = i;
                let r = self.hub.base().regler(parametres::APPARENCE, parametres::APPARENCES[i].0);
                self.signaler(r);
                self.prefs_vues = None;
                ctx.request_repaint();
            }
            parametres::Action::Verifier => self.maj.verifier(ctx, true),
            parametres::Action::Installer => self.maj.installer(ctx),
            parametres::Action::Redemarrer => self.maj.redemarrer(ctx),
            parametres::Action::Deformer(oui) => self.deformer(oui),
            parametres::Action::Auto(oui) => {
                let r = self.hub.base().regler(parametres::MAJ_AUTO, if oui { "" } else { "non" });
                self.signaler(r);
            }
        }
    }

    fn agir_extensions(&mut self, ctx: &egui::Context, a: extensions::Action) {
        let (b, e, page) = (self.hub.base(), &mut self.extensions, &mut self.parametres.extensions);
        let r = match a {
            extensions::Action::Fonction(f, oui) => {
                if f == Fonction::Appels {
                    self.sonner.store(oui, Relaxed);
                    if !oui {
                        self.telephone.raccrocher();
                    }
                }
                e.regler_fonction(b, f, oui)
            }
            extensions::Action::Activer(id, oui) => e.activer(b, &id, oui),
            extensions::Action::Retirer(id) => e.retirer(b, &id),
            extensions::Action::Choisir => {
                page.candidate = None;
                page.choisir(ctx);
                Ok(())
            }
            extensions::Action::Annuler => {
                page.candidate = None;
                Ok(())
            }
            extensions::Action::Installer => match page.candidate.take() {
                Some(Ok(c)) => e.installer(b, c),
                _ => Ok(()),
            },
        };
        self.signaler(r);
        self.partira = Default::default();
        self.recharger();
    }

    /// Ce que les extensions font du brouillon. Calculé à chaque changement, pas à chaque image.
    fn preparer_envoi(&mut self) {
        if self.partira.0 != self.brouillon {
            self.partira = (self.brouillon.clone(), self.extensions.a_l_envoi(self.brouillon.trim()));
        }
    }

    fn suivre_extensions(&mut self) {
        self.parametres.extensions.relever(&self.extensions);
        let r = self.extensions.pannes(self.hub.base());
        let l = self.signaler(r);
        if !l.is_empty() {
            self.avis = Some((format!("{} ne répond pas bien : extension désactivée.", l.join(", ")), 0.0));
        }
    }

    fn agir_appareils(&mut self, a: appareils::Action) {
        match a {
            appareils::Action::Chercher(par_whatsapp) => self.hub.chercher_appareils(par_whatsapp),
            appareils::Action::Annuler => self.hub.annuler_recherche(),
            appareils::Action::Repondre(code) => self.hub.repondre_demande(code.as_deref()),
            appareils::Action::Lire(t) => {
                let ok = self.hub.lire_demande(&t);
                self.parametres.appareils.lue(ok);
            }
            appareils::Action::Adopter => {
                let r = self.hub.adopter_compte();
                self.signaler(r);
                self.compte_ferme(Reseau::Lazarus);
            }
            appareils::Action::Oublier(id) => {
                let r = self.hub.oublier_appareil(&id);
                self.signaler(r);
                self.recharger();
            }
        }
    }

    /// Les conversations de ce réseau viennent d'être effacées.
    fn compte_ferme(&mut self, r: Reseau) {
        if r == Reseau::Lazarus {
            self.telephone.raccrocher();
            // Ces lignes iraient dans des conversations qui n'existent plus.
            self.appels.try_iter().for_each(drop);
            let x = self.hub.base().regler(comptes::MA_PHOTO, "");
            self.signaler(x);
        }
        if self.active.as_ref().is_some_and(|c| c.reseau == r) {
            self.active = None;
            self.modifie = None;
            self.brouillon.clear();
            self.messages.clear();
        }
        self.recharger();
    }

    fn maj_auto(&self) -> bool {
        self.hub.base().reglage(parametres::MAJ_AUTO).ok().flatten().as_deref() != Some("non")
    }

    fn panneau_page(&mut self, ui: &mut egui::Ui, mobile: bool) {
        match self.page {
            Page::Fil => self.panneau_fil(ui, mobile),
            Page::Comptes => self.panneau_comptes(ui, mobile),
            Page::Parametres => {
                ui.horizontal(|ui| {
                    if mobile && fil::retour(ui) {
                        self.page = Page::Fil;
                    }
                    ui.label(RichText::new("Paramètres").font(theme::bold(20.0)));
                });
                ui.add_space(6.0);
                let c = parametres::Choix {
                    extensions: &self.extensions,
                    auto: self.maj_auto(),
                    apparence: self.apparence,
                    deformer: self.telephone.deformee(),
                };
                if let Some(a) = self.parametres.afficher(ui, &self.hub, &self.maj, c, mobile) {
                    self.agir_maj(ui.ctx(), a);
                }
            }
        }
    }

    fn panneau_comptes(&mut self, ui: &mut egui::Ui, mobile: bool) {
        ui.horizontal(|ui| {
            if mobile && fil::retour(ui) {
                self.page = Page::Fil;
            }
            ui.label(RichText::new("Comptes").font(theme::bold(20.0)));
        });
        ui.add_space(6.0);
        let action = egui::ScrollArea::vertical()
            .id_salt("comptes")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(640.0));
                self.comptes.afficher(ui, &self.hub, &mut self.galerie)
            })
            .inner;
        match action {
            Some(comptes::Action::Commander(r, c)) => self.hub.commander(r, c),
            Some(comptes::Action::Deconnecter(r)) => {
                let x = self.hub.deconnecter(r);
                self.signaler(x);
                self.compte_ferme(r);
            }
            Some(comptes::Action::Inviter(n)) => {
                let r = self.hub.inviter_numero(&n);
                self.comptes.invite(r);
            }
            Some(comptes::Action::RetirerPhoto) => self.changer_photo(None),
            None => {}
        }
    }

    fn panneau_fil(&mut self, ui: &mut egui::Ui, mobile: bool) {
        let ouverte = self.active.as_ref().and_then(|a| {
            let p = self.personnes.iter().find(|p| p.a(a))?;
            Some((p.comptes.iter().find(|c| c.cle == *a)?.clone(), p.clone()))
        });
        let Some((c, qui)) = ouverte else {
            ui.centered_and_justified(|ui| ui.label(RichText::new("Choisissez une conversation.").color(theme::MUTED())));
            return;
        };
        let mut a = fil::Actions::default();
        // Les clés Lazarus sont ici : un appareil invité ne peut pas appeler.
        let joignable = self.extensions.a(Fonction::Appels)
            && c.cle.reseau.chiffre()
            && !c.groupe
            && !self.hub.invite()
            && self.contact.as_ref().is_some_and(|k| k.etat == EtatContact::Accepte);
        let appel = joignable.then(|| self.telephone.vue().is_none());
        fil::entete(ui, fil::Entete { c: &c, contact: self.contact.as_ref(), fiche: self.fiche, appel, mobile }, &mut a, &mut self.galerie);
        fil::onglets(ui, &c, &qui, &mut a);
        ui.separator();
        if self.fiche {
            let f = fiche::Fiche {
                c: &c,
                contact: self.contact.as_ref(),
                qui: &qui,
                presents: &self.presents,
                tous: &self.personnes,
                recherche: &mut self.recherche,
                bloquer: &mut self.bloquer,
            };
            fiche::afficher(ui, f, &mut a, &mut self.galerie);
        } else {
            self.preparer_envoi();
            let micro = self.telephone.vue().is_none();
            let demande = self.contact.as_ref().is_some_and(|k| k.etat == EtatContact::Demande);
            egui::Panel::bottom("saisie").frame(egui::Frame::new().inner_margin(Margin::symmetric(0, 8))).show_separator_line(false).show(
                ui,
                |ui| {
                    if demande {
                        return fil::demande(ui, &c.titre, &mut a);
                    }
                    let r = fil::saisie(
                        ui,
                        fil::Saisie {
                            brouillon: &mut self.brouillon,
                            piece: self.piece.as_ref(),
                            modifie: self.modifie.is_some(),
                            reseau: c.cle.reseau,
                            mobile,
                            gifs: &mut self.gifs,
                            dictee: self.dictee.as_ref().map(|d| &d.0),
                            micro,
                            avec_gifs: self.extensions.a(Fonction::Gifs),
                            avec_vocaux: self.extensions.a(Fonction::Vocaux),
                            partira: self.partira.1.as_deref(),
                        },
                        &mut a,
                        &mut self.galerie,
                    );
                    if let Some(v) = emoji::a_garder() {
                        let r = self.hub.base().regler("emojis", &v);
                        self.signaler(r);
                    }
                    if let Some(k) = self.gifs.a_garder.take() {
                        let r = self.hub.base().regler(gifs::CLE, &k);
                        self.signaler(r);
                    }
                    if std::mem::take(&mut self.focus_saisie) {
                        r.request_focus();
                    }
                    if r.lost_focus() {
                        self.garder_brouillon();
                    }
                },
            );
            let v = fil::Vue {
                c: &c,
                notes: &self.notes,
                invitations: &self.invitations,
                apercus: &self.apercus,
                membres: &self.membres,
                affiches: &self.affiches,
                liens: self.extensions.a(Fonction::Liens),
                mobile,
            };
            fil::messages(ui, &v, &self.messages, &mut a, &mut self.galerie);
        }

        if let Some(g) = a.dicter {
            self.dicter(ui.ctx(), g);
        }
        if a.appeler {
            self.telephone.appeler(&c.cle.id);
        }
        if a.details {
            (self.fiche, self.bloquer) = (!self.fiche, false);
            if self.fiche {
                for x in &qui.comptes {
                    self.hub.commander(x.cle.reseau, Commande::ChargerParticipants { conv: x.cle.id.clone() });
                }
                self.recharger();
            }
        }
        if let Some(x) = a.aller {
            self.choisir(Some(x));
            return;
        }
        if let Some(x) = a.joindre {
            let r = self.hub.base().regrouper(&c.cle, &x);
            self.signaler(r);
            self.recherche.clear();
            self.recharger();
        }
        if let Some(t) = a.inviter {
            let r = self.hub.accepter_invitation(&c.cle, &t);
            if !self.signaler(r) {
                self.page = Page::Comptes;
                self.avis = Some(("Créez votre compte Lazarus, puis revenez accepter l'invitation.".into(), 0.0));
            }
            self.recharger();
        }
        if let Some(x) = a.separer {
            let r = self.hub.base().separer(&x);
            self.signaler(r);
            self.recharger();
        }
        if let Some(v) = a.verifie {
            let r = self.hub.verifier_contact(&c.cle.id, v);
            self.signaler(r);
            self.recharger();
        }
        if a.accepter {
            self.hub.commander(c.cle.reseau, Commande::AccepterContact { conv: c.cle.id.clone() });
        }
        if a.bloquer {
            self.telephone.oublier(&c.cle.id);
            self.hub.commander(c.cle.reseau, Commande::BloquerContact { conv: c.cle.id.clone() });
            self.choisir(None);
            return;
        }
        if a.retirer {
            self.retirer_piece();
        }
        if a.annuler {
            self.finir_modification();
            self.focus_saisie = true;
        }
        if let Some((id, emoji)) = a.reagir {
            let r = self.hub.reagir(&c.cle, &id, &emoji);
            self.signaler(r);
            self.recharger();
        }
        let mut quitter = false;
        if let Some(m) = a.supprimer.and_then(|id| self.messages.iter().find(|m| m.id == id)) {
            if self.modifie.as_ref() == Some(&m.id) {
                quitter = true;
            }
            let r = self.hub.supprimer(m);
            self.signaler(r);
            self.recharger();
        }
        if quitter {
            self.finir_modification();
        }
        if let Some(m) = a.modifier.and_then(|id| self.messages.iter().find(|m| m.id == id)).cloned() {
            self.garder_brouillon();
            self.retirer_piece();
            self.modifie = Some(m.id);
            self.brouillon = m.texte;
            self.focus_saisie = true;
        }
        if a.envoyer && self.modifie.is_some() {
            // La dernière lettre a pu être tapée pendant cette image.
            self.preparer_envoi();
            let texte = self.partira.1.clone().unwrap_or_else(|| self.brouillon.trim().to_string());
            if let Some(id) = self.modifie.clone().filter(|_| !texte.is_empty()) {
                if self.messages.iter().any(|m| m.id == id && m.texte != texte) {
                    self.hub.commander(c.cle.reseau, Commande::Modifier { conv: c.cle.id.clone(), id, texte });
                }
                self.finir_modification();
                self.focus_saisie = true;
            }
        } else if a.envoyer && (self.piece.is_some() || !self.brouillon.trim().is_empty()) {
            self.preparer_envoi();
            let texte = self.partira.1.as_deref().unwrap_or(&self.brouillon);
            let r = self.hub.envoyer_media(&c.cle, texte, self.piece.clone());
            let ok = r.is_ok();
            self.signaler(r);
            if ok {
                self.piece = None;
                self.brouillon.clear();
                self.garder_brouillon();
            }
            self.focus_saisie = true;
            self.recharger();
        }
        if let Some(id) = a.renvoyer {
            let r = self.hub.renvoyer(&c.cle, &id);
            self.signaler(r);
            self.recharger();
        }
        if a.retour {
            if std::mem::take(&mut self.fiche) {
                return;
            }
            self.choisir(None);
        }
    }

    fn bandeau(&mut self, ctx: &egui::Context) {
        let t = ctx.input(|i| i.time);
        let Some((texte, fin)) = &mut self.avis else { return };
        if *fin == 0.0 {
            *fin = t + 6.0;
        }
        if t > *fin {
            self.avis = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        egui::Area::new(egui::Id::new("avis")).order(egui::Order::Foreground).anchor(egui::Align2::CENTER_BOTTOM, [0.0, -72.0]).show(
            ctx,
            |ui| {
                theme::card_ex(ui, theme::CARD(), egui::Stroke::new(1.0, theme::WARN()), 4, Margin::same(12), |ui| {
                    ui.set_max_width(360.0);
                    ui.label(texte.as_str());
                });
            },
        );
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if let Some(t) = self.a_coller.take() {
            raw.events.push(egui::Event::Paste(t));
        }
        clavier::avant(ctx, &mut raw.events);
        if let Some(m) = insets::current_px() {
            if self.marges.0 != m {
                self.marges = (m, ctx.input(|i| i.time));
            }
            let k = ctx.pixels_per_point().max(0.5);
            raw.safe_area_insets =
                Some(egui::SafeAreaInsets(egui::epaint::MarginF32 { top: m[0] / k, right: m[1] / k, bottom: m[2] / k, left: m[3] / k }));
        }
    }

    fn on_exit(&mut self) {
        self.garder_brouillon();
        if self.telephone.vue().is_some() {
            self.telephone.raccrocher();
            self.suivre_appels();
            // Le temps que l'adieu parte.
            std::thread::sleep(Duration::from_millis(400));
        }
    }

    /// Aussi quand la fenêtre est réduite, là où le système le permet.
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.relever(ctx);
        self.suivre_appels();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.suivre_images(&ctx);
        self.suivre_dictee(&ctx);
        self.suivre_extensions();
        if self.maj.a_verifier() && self.maj_auto() {
            self.maj.verifier(&ctx, false);
        }
        let t = ctx.input(|i| i.time);
        if t - self.marges.1 < 0.6 {
            ctx.request_repaint(); // clavier en mouvement
        }
        ctx.request_repaint_after(Duration::from_secs(if insets::current_px().is_some() { 1 } else { 5 }));
        let ecran = ctx.content_rect();
        let mobile = ecran.width() < MOBILE;
        self.suivre_systeme(&ctx, mobile);
        polices::suivre(&ctx);
        if ctx.input(|i| i.key_pressed(egui::Key::BrowserBack) || i.key_pressed(egui::Key::Escape))
            && !fil::fermer_menu(&ctx)
            && !emoji::fermer(&ctx)
            && !self.gifs.fermer(&ctx)
        {
            if self.galerie.agrandie() {
                self.galerie.fermer();
            } else if self.dictee.take().is_some() {
                // Enregistrement abandonné.
            } else if self.modifie.is_some() && self.page == Page::Fil {
                self.finir_modification();
            } else if self.page != Page::Fil {
                self.page = Page::Fil;
            } else if self.fiche {
                self.fiche = false;
            } else if mobile && self.active.is_some() {
                self.choisir(None);
            }
        }
        // Ctrl+F : rechercher ; Ctrl+, : comptes.
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("recherche")));
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma)) {
            self.basculer(Page::Comptes);
        }
        // Marges système (encoche, barre de navigation, clavier).
        let vue = ctx.viewport_rect();
        let marge = Margin {
            left: 12i8.saturating_add((ecran.left() - vue.left()).clamp(0.0, 100.0) as i8),
            right: 12i8.saturating_add((vue.right() - ecran.right()).clamp(0.0, 100.0) as i8),
            top: 10i8.saturating_add((ecran.top() - vue.top()).clamp(0.0, 100.0) as i8),
            bottom: 4,
        };
        let bas = (vue.bottom() - ecran.bottom()).max(0.0);
        if bas > 0.0 {
            // Le clavier dépasse ce que `Margin` (i8) peut exprimer : un panneau vide prend la place.
            egui::Panel::bottom("bas").exact_size(bas).show_separator_line(false).show(ui, |_| {});
        }
        let mut marge = marge;
        if let Some(v) = self.telephone.vue() {
            // Le temps qui passe, et une liaison qui se dégrade.
            ctx.request_repaint_after(Duration::from_millis(500));
            let nom = nom_contact(&self.noms, &v.conv);
            let cadre = egui::Frame::new().fill(theme::CARD()).inner_margin(Margin { bottom: 10, ..marge });
            let deformer = self.telephone.deformee();
            let a = egui::Panel::top("appel").frame(cadre).show(ui, |ui| appel::barre(ui, &v, &nom, deformer, mobile)).inner;
            marge.top = 10;
            if let Some(a) = a {
                self.agir_appel(a);
            }
        }
        let cadre = egui::Frame::new().fill(theme::CARBON()).inner_margin(marge);
        if mobile {
            egui::CentralPanel::default().frame(cadre).show(ui, |ui| match self.page {
                Page::Fil if self.active.is_none() => self.panneau_liste(ui),
                _ => self.panneau_page(ui, true),
            });
        } else {
            egui::Panel::left("liste")
                .default_size(330.0)
                .size_range(260.0..=460.0)
                .frame(egui::Frame::new().fill(theme::PANEL()).inner_margin(marge))
                .show(ui, |ui| self.panneau_liste(ui));
            egui::CentralPanel::default().frame(cadre).show(ui, |ui| self.panneau_page(ui, false));
        }
        self.galerie.agrandissement(&ctx, mobile);
        self.bandeau(&ctx);
        self.presse_papiers(&ctx);
        clavier::apres(&ctx);
    }
}
