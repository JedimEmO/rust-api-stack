CREATE TABLE IF NOT EXISTS users (
    username      text PRIMARY KEY,
    password_hash text NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    user_id    text   NOT NULL,
    id         text   NOT NULL,
    tenant     text,
    issued_at  bigint NOT NULL,
    expires_at bigint NOT NULL,
    PRIMARY KEY (user_id, id)
);
CREATE INDEX IF NOT EXISTS sessions_expires_at ON sessions (expires_at);

CREATE TABLE IF NOT EXISTS members (
    board   text    NOT NULL,
    user_id text    NOT NULL,
    owner   boolean NOT NULL,
    PRIMARY KEY (board, user_id)
);

CREATE TABLE IF NOT EXISTS notes (
    id     bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    board  text NOT NULL,
    author text NOT NULL,
    text   text NOT NULL
);
CREATE INDEX IF NOT EXISTS notes_board ON notes (board, id);
