-- The relay sees neither the text nor the declared sender: only a recipient, a date and a size. Tables and columns keep
-- the French names of the deployed database: comptes = accounts, cles_uniques = one-time keys, fichiers = files,
-- debits = rates, corps = body, recu = received, taille = size, genre = kind, cle = key, fin = end.
CREATE TABLE IF NOT EXISTS comptes (
  id             TEXT PRIMARY KEY,
  jeton_hash     TEXT NOT NULL UNIQUE,  -- owner's token, hashed
  depot_hash     TEXT NOT NULL,         -- drop token given to contacts, hashed
  identite       TEXT NOT NULL,         -- public identity key (base64)
  enregistrement INTEGER NOT NULL,      -- libsignal “registration id”
  signee         TEXT NOT NULL,         -- current signed key (JSON)
  kyber          TEXT NOT NULL          -- last-resort Kyber key (JSON)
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
  id     TEXT NOT NULL,                 -- chosen by the sender: sending again makes no duplicate
  corps  TEXT NOT NULL,                 -- encrypted envelope (base64)
  recu   INTEGER NOT NULL,
  UNIQUE (compte, id)
);
CREATE INDEX IF NOT EXISTS messages_recu ON messages (recu);

-- Chunks of encrypted files (images, GIFs, profile photos): no name, no kind, no sender.
CREATE TABLE IF NOT EXISTS fichiers (
  compte TEXT NOT NULL REFERENCES comptes(id) ON DELETE CASCADE,  -- recipient
  id     TEXT NOT NULL,                 -- drawn at random by the sender
  n      INTEGER NOT NULL,              -- rank of the chunk
  corps  TEXT NOT NULL,                 -- base64
  taille INTEGER NOT NULL,              -- counted in the quota
  recu   INTEGER NOT NULL,
  UNIQUE (compte, id, n)
);
-- The quota is computed on the index alone, without reading the chunks.
CREATE INDEX IF NOT EXISTS fichiers_quota ON fichiers (compte, taille);
CREATE INDEX IF NOT EXISTS fichiers_recu ON fichiers (recu);

CREATE TABLE IF NOT EXISTS debits (
  cle TEXT PRIMARY KEY,
  n   INTEGER NOT NULL,
  fin INTEGER NOT NULL
) WITHOUT ROWID;
