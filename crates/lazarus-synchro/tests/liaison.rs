//! Deux moteurs sur la même machine, sans Internet.
use lazarus_core::synchro::{Liaison, Nouvelle, Ordre, TicketAppareil};
use lazarus_synchro::Moteur;
use std::time::Duration;
use tokio::sync::mpsc;

struct Poste(Moteur, mpsc::UnboundedReceiver<Nouvelle>);

fn poste(nom: &str) -> Poste {
    lazarus_core::net::crypto_init();
    let (tx, rx) = mpsc::unbounded_channel();
    let vers = move |n| drop(tx.send(n));
    Poste(Moteur::essai(nom, &tokio::runtime::Handle::current(), vers), rx)
}

impl Poste {
    async fn attendre<T>(&mut self, f: impl Fn(&Nouvelle) -> Option<T>) -> T {
        let suite = async {
            loop {
                if let Some(x) = f(&self.1.recv().await.expect("moteur arrêté")) {
                    return x;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(30), suite).await.expect("rien reçu à temps")
    }

    async fn proposer(&mut self) -> (TicketAppareil, String) {
        self.0.ordonner(Ordre::Proposer);
        self.attendre(|n| if let Nouvelle::Ticket(t, c) = n { Some((t.clone(), c.clone())) } else { None }).await
    }

    async fn repondre(&mut self, t: &TicketAppareil, code: &str) -> Result<String, String> {
        self.0.ordonner(Ordre::Lier(t.clone(), code.into()));
        self.attendre(|n| match n {
            Nouvelle::Lie(nom) => Some(Ok(nom.clone())),
            Nouvelle::Echec(e) => Some(Err(e.clone())),
            _ => None,
        })
        .await
    }

    async fn ouverte(&mut self) -> String {
        self.attendre(|n| if let Nouvelle::Ouverte(i) = n { Some(i.clone()) } else { None }).await
    }
}

fn faux(code: &str) -> String {
    format!("{:06}", (code.parse::<u32>().unwrap() + 1) % 1_000_000)
}

#[tokio::test(flavor = "multi_thread")]
async fn relier_echanger_puis_oublier() {
    let (mut pc, mut tel) = (poste("pc"), poste("tel"));
    let (t, code) = tel.proposer().await;
    assert_eq!((t.nom.as_str(), code.len()), ("tel", 6));
    assert!(pc.repondre(&t, &faux(&code)).await.unwrap_err().contains("bon code"));
    assert_eq!(pc.repondre(&t, &code).await, Ok("tel".into()));
    let (id_tel, id_pc) = (pc.ouverte().await, tel.ouverte().await);
    assert_ne!(id_tel, id_pc);

    // Dans les deux sens, avec un gros fichier.
    let gros = vec![7u8; 5_000_000];
    pc.0.ordonner(Ordre::Envoyer { pair: id_tel.clone(), texte: "é".into(), blob: gros.clone() });
    tel.0.ordonner(Ordre::Envoyer { pair: id_pc.clone(), texte: "retour".into(), blob: vec![] });
    let recu =
        |n: &Nouvelle| if let Nouvelle::Recu { pair, texte, blob } = n { Some((pair.clone(), texte.clone(), blob.clone())) } else { None };
    assert_eq!(tel.attendre(recu).await, (id_pc.clone(), "é".into(), gros));
    assert_eq!(pc.attendre(recu).await, (id_tel.clone(), "retour".into(), vec![]));

    // Le ticket ne sert qu'une fois.
    let mut intrus = poste("intrus");
    assert!(intrus.repondre(&t, &code).await.is_err());

    // Oublié d'un côté : la connexion tombe et ne revient pas.
    tel.0.ordonner(Ordre::Oublier(id_pc));
    pc.attendre(|n| matches!(n, Nouvelle::Fermee(_)).then_some(())).await;
    while tel.1.try_recv().is_ok() {}
    tokio::time::sleep(Duration::from_secs(3)).await;
    while let Ok(n) = tel.1.try_recv() {
        assert!(!matches!(n, Nouvelle::Ouverte(_)));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn trois_essais_puis_plus_rien() {
    let (mut pc, mut tel) = (poste("pc"), poste("tel"));
    let (t, code) = tel.proposer().await;
    for _ in 0..3 {
        assert!(pc.repondre(&t, &faux(&code)).await.is_err());
    }
    assert!(pc.repondre(&t, &code).await.is_err());
    // Une demande annulée ne vaut plus rien.
    let (t, code) = tel.proposer().await;
    tel.0.ordonner(Ordre::Annuler);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(pc.repondre(&t, &code).await.is_err());
}
