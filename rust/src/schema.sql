CREATE TABLE IF NOT EXISTS groups(
  name TEXT PRIMARY KEY, enabled INTEGER NOT NULL DEFAULT 0, initialized INTEGER NOT NULL DEFAULT 0,
  last_ok_at TEXT, last_error TEXT, error_count INTEGER NOT NULL DEFAULT 0, retry_at REAL NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS messages(
  id INTEGER PRIMARY KEY AUTOINCREMENT, group_name TEXT NOT NULL, side TEXT, sender TEXT, kind TEXT,
  fingerprint TEXT, text TEXT, image_path TEXT, role TEXT, question_id INTEGER, seen_at TEXT);
CREATE INDEX IF NOT EXISTS messages_group ON messages(group_name, id);
CREATE INDEX IF NOT EXISTS messages_question ON messages(question_id, id);
CREATE TABLE IF NOT EXISTS questions(
  id INTEGER PRIMARY KEY AUTOINCREMENT, group_name TEXT NOT NULL, student TEXT NOT NULL,
  status TEXT NOT NULL, created_at TEXT, updated_at REAL, kind TEXT, targets TEXT, reason TEXT,
  answer TEXT, ack_state TEXT NOT NULL DEFAULT 'PENDING', attempts INTEGER NOT NULL DEFAULT 0,
  next_try_at REAL NOT NULL DEFAULT 0, last_error TEXT, sent_at TEXT, send_started_at TEXT,
  summary TEXT, check_note TEXT, sent_segments INTEGER NOT NULL DEFAULT 0, ack_at REAL,
  context_searched INTEGER NOT NULL DEFAULT 0, plan TEXT);
CREATE INDEX IF NOT EXISTS questions_status ON questions(status, group_name);
CREATE INDEX IF NOT EXISTS questions_student ON questions(group_name, student, id);
CREATE TABLE IF NOT EXISTS kv(key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE IF NOT EXISTS events(id INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT, level TEXT, text TEXT);
-- Keep imported images in student coursework and in the durable send watermark.
-- Only screen-based comparisons omit them, including on separate reader connections.
CREATE VIEW IF NOT EXISTS screen_messages AS
  SELECT * FROM messages WHERE kind IS NOT 'image' OR NOT EXISTS
    (SELECT 1 FROM kv WHERE key='cache_photo_part:'||messages.id);
