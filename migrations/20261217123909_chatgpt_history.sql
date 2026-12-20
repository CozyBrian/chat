-- What a native ChatGPT thread has said each way, as it is sent back to the
-- model: requests are made with `store: false`, so OpenAI keeps none of it and
-- Chat does. Kept apart from `blocks`, which hold what is shown rather than
-- what was sent. Filed under the thread's `session`, an id Chat makes up.
CREATE TABLE chatgpt_sessions (
    session TEXT PRIMARY KEY,
    -- The local id of the ChatGPT account the turns were sent under. No
    -- credentials are ever stored in this database.
    profile TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE chatgpt_items (
    session TEXT NOT NULL REFERENCES chatgpt_sessions(session) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY (session, seq)
) WITHOUT ROWID;
