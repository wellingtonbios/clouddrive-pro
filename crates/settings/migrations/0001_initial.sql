-- Esquema inicial do CloudDrive Pro.
-- Tokens OAuth NUNCA são armazenados neste banco (seção 14 da especificação) —
-- a tabela accounts guarda apenas `secret_key`, a referência para o cofre do SO.

CREATE TABLE accounts (
    id           TEXT PRIMARY KEY,
    provider     TEXT NOT NULL,
    label        TEXT NOT NULL,
    remote_user  TEXT,
    secret_key   TEXT NOT NULL UNIQUE,
    connected_at TEXT NOT NULL
);

CREATE TABLE drives (
    id                  TEXT PRIMARY KEY,
    label               TEXT NOT NULL,
    letter              TEXT CHECK (letter IS NULL OR length(letter) = 1),
    mount_dir           TEXT,
    kind                TEXT NOT NULL,
    provider            TEXT NOT NULL,
    account_id          TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    root_remote_id      TEXT NOT NULL DEFAULT '',
    access_mode         TEXT NOT NULL DEFAULT 'read_write',
    auto_mount          INTEGER NOT NULL DEFAULT 1,
    cache_max_bytes     INTEGER NOT NULL DEFAULT 0,
    cache_metadata_ttl  INTEGER NOT NULL DEFAULT 60,
    cache_data_ttl      INTEGER NOT NULL DEFAULT 3600,
    cache_encrypt       INTEGER NOT NULL DEFAULT 1,
    bw_download_bps     INTEGER NOT NULL DEFAULT 0,
    bw_upload_bps       INTEGER NOT NULL DEFAULT 0
);

-- Letras de unidade não podem se repetir; NULL (montagem em diretório) não conflita.
CREATE UNIQUE INDEX idx_drives_letter ON drives(letter) WHERE letter IS NOT NULL;

CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE devices (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL,
    platform      TEXT NOT NULL,
    first_seen_at TEXT NOT NULL,
    last_seen_at  TEXT NOT NULL,
    authorized    INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE transfer_history (
    id           TEXT PRIMARY KEY,
    drive_id     TEXT,
    direction    TEXT NOT NULL,
    source       TEXT NOT NULL,
    destination  TEXT NOT NULL,
    size_bytes   INTEGER NOT NULL DEFAULT 0,
    status       TEXT NOT NULL,
    error        TEXT,
    started_at   TEXT NOT NULL,
    finished_at  TEXT
);

CREATE INDEX idx_transfer_history_started ON transfer_history(started_at);

-- Fila persistente de transferências (seção 5: retomada após interrupções).
CREATE TABLE transfer_queue (
    id           TEXT PRIMARY KEY,
    kind         TEXT NOT NULL,
    payload      TEXT NOT NULL,
    state        TEXT NOT NULL DEFAULT 'pending',
    progress     INTEGER NOT NULL DEFAULT 0,
    total_bytes  INTEGER NOT NULL DEFAULT 0,
    resume_state TEXT,
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);
