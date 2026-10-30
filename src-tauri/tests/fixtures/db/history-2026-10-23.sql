-- transcript_history.db as created by Taurscribe at commit c0dd6f0 (2026-10-23),
-- its own schema code, plus a few sample rows. Used by the upgrade test in src/db.rs.
PRAGMA foreign_keys=OFF;
BEGIN TRANSACTION;
CREATE TABLE transcriptions (
            id                  INTEGER PRIMARY KEY AUTOINCREMENT,
            created_at          TEXT NOT NULL,
            transcript          TEXT NOT NULL,
            engine              TEXT NOT NULL,
            duration_ms         INTEGER,
            grammar_llm_used    INTEGER NOT NULL,
            processing_time_ms  INTEGER,
            model_id            TEXT,
            audio_source        TEXT,
            kind                TEXT,
            source_path         TEXT,
            import_method       TEXT,
            job_id              TEXT
        );
INSERT INTO transcriptions VALUES(1,'2026-10-20T14:03:11.250+00:00','Send the release notes to Priya before Friday.','granite',4200,0,610,'granite-speech-5-nc','microphone','dictation',NULL,NULL,NULL);
INSERT INTO transcriptions VALUES(2,'2026-10-21T09:15:00-04:00','Quarterly budget review moved to Thursday.','whisper',3100,1,820,'base.en-q5_1',NULL,NULL,NULL,NULL,NULL);
INSERT INTO transcriptions VALUES(3,'2026-10-22T18:00:00+00:00','Imported lecture about photosynthesis.','whisper',600000,0,41000,'small-q5_1','file','file',NULL,NULL,NULL);
CREATE TABLE meetings (
            id                  INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id          TEXT UNIQUE NOT NULL,
            title               TEXT NOT NULL,
            platform            TEXT NOT NULL,
            app_name            TEXT NOT NULL,
            url                 TEXT NOT NULL,
            created_at          TEXT NOT NULL,
            duration_ms         INTEGER NOT NULL,
            audio_path          TEXT,
            transcript_raw      TEXT NOT NULL,
            summary             TEXT,
            action_items        TEXT,
            category            TEXT NOT NULL,
            speaker_count       INTEGER NOT NULL DEFAULT 1,
            reviewed            INTEGER NOT NULL DEFAULT 0
        , transcription_model TEXT, parts INTEGER NOT NULL DEFAULT 1, recording_sources TEXT);
INSERT INTO meetings VALUES(1,'call_1','Budget sync','zoom','zoom.us','','2026-10-22T15:00:00+00:00',600000,NULL,'Sam: The budget is final. You: I will send it today.','["Budget is final"]','[{"text":"Send the budget","assignee":"You"}]','General',2,1,'granite-speech-5-nc',1,NULL);
CREATE TABLE meeting_tags (
            meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
            tag TEXT NOT NULL,
            PRIMARY KEY(meeting_id, tag)
        );
CREATE TABLE meeting_turns (
            id                  INTEGER PRIMARY KEY AUTOINCREMENT,
            meeting_id          INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
            speaker_id          TEXT NOT NULL,
            speaker_name        TEXT NOT NULL,
            start_ms            INTEGER NOT NULL,
            end_ms              INTEGER NOT NULL,
            channel             INTEGER NOT NULL,
            text                TEXT NOT NULL,
            snippet_path        TEXT,
            candidate_snippets  TEXT,
            current_snippet_idx INTEGER DEFAULT 0
        );
INSERT INTO meeting_turns VALUES(1,1,'sam','Sam',0,4000,1,'The budget is final.',NULL,NULL,0);
INSERT INTO meeting_turns VALUES(2,1,'speaker_you','You',4500,7000,0,'I will send it today.',NULL,NULL,0);
CREATE TABLE speaker_vault (
            id                  TEXT PRIMARY KEY,
            name                TEXT NOT NULL,
            created_at          TEXT NOT NULL,
            sample_count        INTEGER NOT NULL DEFAULT 1,
            last_seen           TEXT NOT NULL,
            snippet_path        TEXT,
            features_json       TEXT,
            embedding_json      TEXT,
            candidate_snippets  TEXT
        , meeting_count INTEGER NOT NULL DEFAULT 0);
INSERT INTO speaker_vault VALUES('sam','Sam','2026-10-22T15:10:00+00:00',3,'2026-10-22T15:10:00+00:00',NULL,NULL,NULL,NULL,1);
CREATE TABLE meeting_speaker_merges (
            id                  INTEGER PRIMARY KEY AUTOINCREMENT,
            meeting_id          INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
            from_speaker_id     TEXT NOT NULL,
            from_speaker_name   TEXT NOT NULL,
            into_speaker_id     TEXT NOT NULL,
            into_speaker_name   TEXT NOT NULL,
            turns_json          TEXT NOT NULL,
            created_at          TEXT NOT NULL
        );
CREATE TABLE my_voice (
            id                  INTEGER PRIMARY KEY CHECK (id = 1),
            embedding_json      TEXT NOT NULL,
            speech_seconds      REAL NOT NULL,
            created_at          TEXT NOT NULL
        );
CREATE TABLE speaker_voiceprints (
            id              INTEGER PRIMARY KEY AUTOINCREMENT,
            person_id       TEXT NOT NULL,
            embedding_json  TEXT NOT NULL,
            clip_path       TEXT,
            meeting_id      INTEGER,
            created_at      TEXT NOT NULL
        );
CREATE TABLE speaker_rejections (
            person_id       TEXT NOT NULL,
            meeting_id      INTEGER NOT NULL,
            speaker_id      TEXT NOT NULL,
            embedding_json  TEXT,
            created_at      TEXT NOT NULL,
            PRIMARY KEY (person_id, meeting_id, speaker_id)
        );
CREATE TABLE voice_file_prints (
            path            TEXT PRIMARY KEY,
            embedding_json  TEXT NOT NULL
        );
INSERT INTO sqlite_sequence VALUES('speaker_voiceprints',0);
INSERT INTO sqlite_sequence VALUES('transcriptions',3);
INSERT INTO sqlite_sequence VALUES('meetings',1);
INSERT INTO sqlite_sequence VALUES('meeting_turns',2);
CREATE INDEX idx_transcriptions_created_at
            ON transcriptions(created_at DESC);
CREATE UNIQUE INDEX idx_transcriptions_job_id ON transcriptions(job_id);
CREATE INDEX idx_meetings_created_at
            ON meetings(created_at DESC);
CREATE INDEX idx_meeting_turns_meeting_id
            ON meeting_turns(meeting_id, start_ms ASC);
CREATE INDEX idx_meeting_speaker_merges_meeting_id
            ON meeting_speaker_merges(meeting_id, id);
CREATE UNIQUE INDEX idx_voiceprints_person_clip
            ON speaker_voiceprints(person_id, clip_path);
CREATE INDEX idx_voiceprints_person
            ON speaker_voiceprints(person_id);
COMMIT;
