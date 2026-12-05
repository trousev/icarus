-- Ядро схемы: люди, группы и разговоры. Остальное приезжает вместе с фичами.
--
-- pgvector ставится здесь же, чтобы инсталляция сразу умела искать по смыслу.
-- Размерность колонки фиксирует N, поэтому сами колонки появятся вместе с памятью:
-- открытый вопрос в ../README.md.

CREATE EXTENSION IF NOT EXISTS vector;

CREATE TABLE app_user (
    id           uuid PRIMARY KEY,
    display_name text NOT NULL,
    role         text NOT NULL DEFAULT 'guest' CHECK (role IN ('guest', 'user', 'admin')),
    created_at   timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE app_group (
    id         uuid PRIMARY KEY,
    name       text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

-- Человек может состоять в нескольких группах (спека §3).
CREATE TABLE membership (
    user_id  uuid NOT NULL REFERENCES app_user (id) ON DELETE CASCADE,
    group_id uuid NOT NULL REFERENCES app_group (id) ON DELETE CASCADE,
    PRIMARY KEY (user_id, group_id)
);

-- Разговор: личный (group_id IS NULL) или групповой. Контекст задаётся при создании
-- и дальше не меняется — сменить группу значит начать новый разговор.
CREATE TABLE chat (
    id         uuid PRIMARY KEY,
    owner_id   uuid NOT NULL REFERENCES app_user (id) ON DELETE CASCADE,
    group_id   uuid REFERENCES app_group (id) ON DELETE CASCADE,
    title      text,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX chat_owner_idx ON chat (owner_id, created_at DESC);
