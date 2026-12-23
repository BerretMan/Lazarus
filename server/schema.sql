-- Le relais ne voit ni le texte ni l'expéditeur déclaré : seulement un destinataire, une date et une taille.
CREATE TABLE IF NOT EXISTS comptes (
  id             TEXT PRIMARY KEY,
  jeton_hash     TEXT NOT NULL UNIQUE,  -- jeton du propriétaire, haché
  depot_hash     TEXT NOT NULL,         -- jeton de dépôt donné aux contacts, haché
  identite       TEXT NOT NULL,         -- clé publique d'identité (base64)
  enregistrement INTEGER NOT NULL,      -- « registration id » libsignal
  signee         TEXT NOT NULL,         -- clé signée courante (JSON)
  kyber          TEXT NOT NULL          -- clé Kyber de dernier recours (JSON)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS cles_uniques (
  compte TEXT NOT NULL REFERENCES comptes(id) ON DELETE CASCADE,
  genre  TEXT NOT NULL CHECK (genre IN ('ec', 'kyber')),
  id     INTEGER NOT NULL,
  cle    TEXT NOT NULL,                 -- JSON
  PRIMARY KEY (compte, genre, id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS messages (
  n      INTEGER PRIMARY KEY AUTOINCREMENT,
  compte TEXT NOT NULL REFERENCES comptes(id) ON DELETE CASCADE,
  id     TEXT NOT NULL,                 -- choisi par l'expéditeur : un renvoi ne fait pas de doublon
  corps  TEXT NOT NULL,                 -- enveloppe chiffrée (base64)
  recu   INTEGER NOT NULL,
  UNIQUE (compte, id)
);
CREATE INDEX IF NOT EXISTS messages_recu ON messages (recu);

-- Morceaux de fichiers chiffrés (images, GIF, photos de profil) : ni nom, ni genre, ni expéditeur.
CREATE TABLE IF NOT EXISTS fichiers (
  compte TEXT NOT NULL REFERENCES comptes(id) ON DELETE CASCADE,  -- destinataire
  id     TEXT NOT NULL,                 -- choisi au hasard par l'expéditeur
  n      INTEGER NOT NULL,              -- rang du morceau
  corps  TEXT NOT NULL,                 -- base64
  taille INTEGER NOT NULL,              -- décomptée du quota
  recu   INTEGER NOT NULL,
  UNIQUE (compte, id, n)
);
-- Le quota se calcule sur l'index seul, sans relire les morceaux.
CREATE INDEX IF NOT EXISTS fichiers_quota ON fichiers (compte, taille);
CREATE INDEX IF NOT EXISTS fichiers_recu ON fichiers (recu);

CREATE TABLE IF NOT EXISTS debits (
  cle TEXT PRIMARY KEY,
  n   INTEGER NOT NULL,
  fin INTEGER NOT NULL
) WITHOUT ROWID;
