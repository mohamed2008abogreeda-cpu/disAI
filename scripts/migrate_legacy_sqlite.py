#!/usr/bin/env python3
"""Idempotent migration tool: legacy Bun bot.sqlite -> Rust Bot Fleet fleet.db.

Usage:
    python scripts/migrate_legacy_sqlite.py <legacy_bot_sqlite> <target_fleet_db>

Migrates:
  - long_term_memories -> memory_entry (approved, with Arabic normalization & tokens)
  - user_profiles + user_relationships -> profile_card (preserving aliases, prefs & notes)
  - guild_settings -> guild_memory_policy
"""

from __future__ import annotations

import datetime as dt
import json
import re
import sqlite3
import sys
import unicodedata
from pathlib import Path

BOT_ID_MAP = {
    3: "bot-1",  # نورا
    4: "bot-2",  # ارثر
}

ARABIC_DIACRITICS_RE = re.compile(r"[\u064B-\u065F\u0670\u0640]")
TOKEN_SPLIT_RE = re.compile(r"[^\w\u0621-\u064A]+", re.UNICODE)


def normalize_arabic(text: str) -> str:
    """Matches crates/arabic-text basic normalization for search & matching."""
    out = unicodedata.normalize("NFKC", text or "").lower()
    out = ARABIC_DIACRITICS_RE.sub("", out)
    out = (
        out.replace("أ", "ا")
        .replace("إ", "ا")
        .replace("آ", "ا")
        .replace("ٱ", "ا")
        .replace("ة", "ه")
        .replace("ى", "ي")
        .replace("ؤ", "و")
        .replace("ئ", "ي")
    )
    return " ".join(out.split())


def search_tokens(normalized: str) -> str:
    tokens = [t for t in TOKEN_SPLIT_RE.split(normalized) if len(t) >= 2]
    # Deduplicate while preserving order
    seen: set[str] = set()
    uniq: list[str] = []
    for tok in tokens:
        if tok not in seen:
            seen.add(tok)
            uniq.append(tok)
    return " ".join(uniq)


def parse_unix_ts(raw: str | int | None) -> int:
    if raw is None:
        return int(dt.datetime.now(dt.timezone.utc).timestamp())
    if isinstance(raw, int):
        return raw
    s = str(raw).strip()
    if not s:
        return int(dt.datetime.now(dt.timezone.utc).timestamp())
    for fmt in ("%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M:%SZ"):
        try:
            return int(dt.datetime.strptime(s[:19], fmt).replace(tzinfo=dt.timezone.utc).timestamp())
        except ValueError:
            continue
    return int(dt.datetime.now(dt.timezone.utc).timestamp())


def safe_json_list(raw: str | None) -> list[str]:
    if not raw:
        return []
    try:
        parsed = json.loads(raw)
        if isinstance(parsed, list):
            return [str(x).strip() for x in parsed if str(x).strip()]
    except (json.JSONDecodeError, TypeError):
        pass
    return []


def migrate(legacy_path: Path, target_path: Path) -> dict[str, int]:
    if not legacy_path.is_file():
        raise FileNotFoundError(f"Legacy database not found: {legacy_path}")
    if not target_path.is_file():
        raise FileNotFoundError(
            f"Target fleet database not found (start fleet once to run migrations): {target_path}"
        )

    src = sqlite3.connect(str(legacy_path))
    src.row_factory = sqlite3.Row
    dst = sqlite3.connect(str(target_path))

    counts = {
        "memories": 0,
        "profiles": 0,
        "relationships_merged": 0,
        "guild_policies": 0,
    }

    try:
        # 1. Load user_relationships grouped by source_user_id
        rels_by_user: dict[str, list[str]] = {}
        try:
            for row in src.execute(
                "SELECT source_user_id, target_name, relation_type, notes FROM user_relationships"
            ):
                uid = str(row["source_user_id"] or "").strip()
                if not uid:
                    continue
                target = str(row["target_name"] or "").strip()
                rtype = str(row["relation_type"] or "").strip()
                notes = str(row["notes"] or "").strip()
                part = f"{target} ({rtype})" if rtype else target
                if notes:
                    part = f"{part}: {notes}"
                if part.strip():
                    rels_by_user.setdefault(uid, []).append(part)
                    counts["relationships_merged"] += 1
        except sqlite3.OperationalError:
            pass

        # 2. Migrate user_profiles -> profile_card (merge duplicates across bots by user_id)
        merged_profiles: dict[str, dict] = {}
        for row in src.execute(
            """
            SELECT user_id, display_name, aliases_json, summary, preferences_json,
                   relationship_with_bot, updated_at
            FROM user_profiles
            """
        ):
            uid = str(row["user_id"] or "").strip()
            if not uid:
                continue
            entry = merged_profiles.setdefault(
                uid,
                {
                    "names": [],
                    "nicknames": [],
                    "style_notes": [],
                    "interests": [],
                    "rel_notes": [],
                    "updated_at": 0,
                },
            )
            name = str(row["display_name"] or "").strip()
            if name and name not in entry["names"]:
                entry["names"].append(name)
            for alias in safe_json_list(row["aliases_json"]):
                if alias not in entry["nicknames"]:
                    entry["nicknames"].append(alias)
            for pref in safe_json_list(row["preferences_json"]):
                if pref not in entry["interests"] and len(entry["interests"]) < 40:
                    entry["interests"].append(pref)
            summary = str(row["summary"] or "").strip()
            if summary and summary not in entry["style_notes"]:
                entry["style_notes"].append(summary)
            rel_bot = str(row["relationship_with_bot"] or "").strip()
            if rel_bot and rel_bot not in entry["rel_notes"]:
                entry["rel_notes"].append(rel_bot)
            entry["updated_at"] = max(entry["updated_at"], parse_unix_ts(row["updated_at"]))

        for uid, rels in rels_by_user.items():
            entry = merged_profiles.setdefault(
                uid,
                {
                    "names": [],
                    "nicknames": [],
                    "style_notes": [],
                    "interests": [],
                    "rel_notes": [],
                    "updated_at": int(dt.datetime.now(dt.timezone.utc).timestamp()),
                },
            )
            for r in rels[:15]:
                if r not in entry["rel_notes"]:
                    entry["rel_notes"].append(r)

        for uid, entry in merged_profiles.items():
            address_as = entry["nicknames"][0] if entry["nicknames"] else (entry["names"][0] if entry["names"] else None)
            rel_text = "\n".join(entry["rel_notes"]) if entry["rel_notes"] else None
            dst.execute(
                """
                INSERT INTO profile_card (
                    user_id, names_json, nicknames_json, address_as, dialect,
                    style_notes_json, interests_json, relationship_notes,
                    avatar_description, timezone, updated_at_unix
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(user_id) DO UPDATE SET
                    names_json = excluded.names_json,
                    nicknames_json = excluded.nicknames_json,
                    address_as = COALESCE(profile_card.address_as, excluded.address_as),
                    style_notes_json = excluded.style_notes_json,
                    interests_json = excluded.interests_json,
                    relationship_notes = excluded.relationship_notes,
                    updated_at_unix = excluded.updated_at_unix
                """,
                (
                    uid,
                    json.dumps(entry["names"], ensure_ascii=False),
                    json.dumps(entry["nicknames"], ensure_ascii=False),
                    address_as,
                    None,
                    json.dumps(entry["style_notes"], ensure_ascii=False),
                    json.dumps(entry["interests"], ensure_ascii=False),
                    rel_text,
                    None,
                    None,
                    entry["updated_at"],
                ),
            )
            counts["profiles"] += 1

        # 3. Migrate long_term_memories -> memory_entry
        for row in src.execute(
            """
            SELECT memory_id, bot_id, scope_type, guild_id, user_id, content, importance, created_at
            FROM long_term_memories
            ORDER BY memory_id ASC
            """
        ):
            content = str(row["content"] or "").strip()
            if not content:
                continue
            bot_id = BOT_ID_MAP.get(row["bot_id"], f"bot-{row['bot_id']}")
            is_server = str(row["scope_type"] or "").lower() == "server"
            scope = "guild_local" if is_server else "shared"
            kind = "guild_local" if is_server else "fact"
            guild_id = str(row["guild_id"] or "dm").strip() or "dm"
            user_id = str(row["user_id"] or "system").strip() or "system"
            importance = int(row["importance"] or 5)
            pinned = 1 if importance >= 9 else 0
            norm = normalize_arabic(content)
            tokens = search_tokens(norm)
            created_unix = parse_unix_ts(row["created_at"])

            dst.execute(
                """
                INSERT INTO memory_entry (
                    id, scope, bot_id, kind, text, normalized_text, search_tokens,
                    pinned, source_guild_id, source_user_id, review_status,
                    last_recalled_at_unix, created_at_unix
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'approved', NULL, ?)
                ON CONFLICT(id) DO UPDATE SET
                    scope = excluded.scope,
                    bot_id = excluded.bot_id,
                    kind = excluded.kind,
                    text = excluded.text,
                    normalized_text = excluded.normalized_text,
                    search_tokens = excluded.search_tokens,
                    pinned = excluded.pinned,
                    source_guild_id = excluded.source_guild_id,
                    source_user_id = excluded.source_user_id
                """,
                (
                    f"legacy-ltm-{row['memory_id']}",
                    scope,
                    bot_id,
                    kind,
                    content,
                    norm,
                    tokens,
                    pinned,
                    guild_id,
                    user_id,
                    created_unix,
                ),
            )
            counts["memories"] += 1

        # 4. Ensure guild_memory_policy entries exist
        now_unix = int(dt.datetime.now(dt.timezone.utc).timestamp())
        for row in src.execute("SELECT DISTINCT guild_id FROM guild_settings WHERE guild_id IS NOT NULL"):
            gid = str(row["guild_id"]).strip()
            if not gid:
                continue
            dst.execute(
                """
                INSERT INTO guild_memory_policy (guild_id, shared_memory_enabled, updated_by, updated_at_unix)
                VALUES (?, 1, 'legacy-migration', ?)
                ON CONFLICT(guild_id) DO NOTHING
                """,
                (gid, now_unix),
            )
            counts["guild_policies"] += 1

        dst.commit()
        return counts
    finally:
        src.close()
        dst.close()


def main() -> int:
    if len(sys.argv) != 3:
        print("Usage: python scripts/migrate_legacy_sqlite.py <legacy_bot.sqlite> <target_fleet.db>", file=sys.stderr)
        return 2
    counts = migrate(Path(sys.argv[1]), Path(sys.argv[2]))
    print(json.dumps(counts, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
