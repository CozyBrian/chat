-- Threads that hand work to each other: a child's parent and the top of its
-- chain, whether it's left out of the sidebar, the permission mode it last
-- reported (to rank it while its session is stopped), and the messages
-- queued behind its running turn with who sent each. Hand-offs are kept in
-- `tasks`, with whether their result is still owed to the parent.
ALTER TABLE threads ADD COLUMN parent INTEGER;
ALTER TABLE threads ADD COLUMN root INTEGER;
ALTER TABLE threads ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
ALTER TABLE threads ADD COLUMN last_mode TEXT;
ALTER TABLE threads ADD COLUMN queued TEXT NOT NULL DEFAULT '[]';
CREATE TABLE tasks (
    id INTEGER PRIMARY KEY,
    parent INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    child INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    prompt TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'general',
    status TEXT NOT NULL,
    result TEXT,
    delivery TEXT NOT NULL DEFAULT 'owed',
    created_at INTEGER NOT NULL,
    ended_at INTEGER
);
