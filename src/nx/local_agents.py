"""Read-only counters. SQL projections keep message content out of Python objects."""
from contextlib import closing
from dataclasses import dataclass
import sqlite3

from .pricing import model_name
from .storage import timestamp


@dataclass(frozen=True, slots=True)
class Usage:
    stamp: int | None
    model: str
    input: int
    cached: int
    output: int
    provider: str = ''
    cache_write: int = 0
    cache_write_hour: int = 0
    owner: str = ''
    reasoning: int = 0

    @property
    def total(self):
        return self.input + self.cached + self.output + self.cache_write + self.cache_write_hour


def stamp(value):
    if isinstance(value, (int, float)) and value > 10**11:
        value /= 1000
    return timestamp(value)


def database(path):
    db = sqlite3.connect(path.resolve().as_uri() + '?mode=ro', uri=True, timeout=1.5)
    db.execute('pragma query_only=on')
    db.execute('pragma trusted_schema=off')
    db.execute('pragma temp_store=memory')
    return closing(db)


def project(paths, query):
    """Use JSON1 to select only metadata, including from pretty-printed JSON."""
    with closing(sqlite3.connect(':memory:')) as db:
        db.execute('pragma temp_store=memory')
        for path in paths:
            try:
                with path.open('rb') as stream:
                    for raw in ([stream.read()] if path.suffix == '.json' else stream):
                        try:
                            yield from db.execute(query, (raw.decode('utf-8-sig'),))
                        except (UnicodeError, sqlite3.Error):
                            continue
            except OSError:
                continue


def zcode(root):
    path = root / 'db/db.sqlite'
    if path.is_file():
        with database(path) as db:
            columns = {row[1] for row in db.execute('pragma table_info(model_usage)')}
            if {'completed_at', 'model_id', 'status', 'input_tokens', 'output_tokens'} <= columns:
                # Legacy versions have fewer counters. Only project allowlisted fields.
                def optional(name):
                    return name if name in columns else 'NULL'

                total = optional('computed_total_tokens')
                provider_total = optional('provider_total_tokens')
                yield from db.execute(f"""
                    SELECT {optional('logical_request_id')}, {optional('attempt_index')},
                           completed_at, model_id, input_tokens, {optional('cache_read_input_tokens')},
                           output_tokens, {optional('reasoning_tokens')}, coalesce({total},{provider_total}),
                           {optional('cache_creation_input_tokens')}
                    FROM model_usage WHERE status='completed' AND completed_at IS NOT NULL
                    AND input_tokens IS NOT NULL AND output_tokens IS NOT NULL ORDER BY completed_at
                """)
                return
    yield from project(root.glob('rollout/model-io-*.jsonl'), """
        SELECT json_extract(?1,'$.requestId'), json_extract(?1,'$.attempt'),
               json_extract(?1,'$.completedAt'), json_extract(?1,'$.model.modelId'),
               json_extract(u,'$.inputTokens'), json_extract(u,'$.cacheReadTokens'),
               json_extract(u,'$.outputTokens'), json_extract(u,'$.reasoningTokens'),
               json_extract(u,'$.totalTokens'), json_extract(u,'$.cacheWriteTokens')
        FROM (SELECT json_extract(?1,'$.response.usage') u)
        WHERE u IS NOT NULL AND coalesce(json_extract(?1,'$.status'),'completed')='completed'
    """)


def opencode(root):
    path = root / 'opencode.db'
    if path.is_file():
        with database(path) as db:
            tables = {r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
            for table in ('session_message', 'message'):
                if table not in tables:
                    continue
                role = 'type' if table == 'session_message' else "json_extract(data,'$.role')"
                yield from db.execute(f"""
                    SELECT id, 0, coalesce(json_extract(data,'$.time.completed'),time_created),
                           coalesce(json_extract(data,'$.modelID'),json_extract(data,'$.model.id'),
                                    json_extract(data,'$.model.modelID'),json_extract(data,'$.model')),
                           json_extract(u,'$.input'), json_extract(u,'$.cache.read'),
                           json_extract(u,'$.output'), json_extract(u,'$.reasoning'),
                           json_extract(u,'$.total'), json_extract(u,'$.cache.write')
                    FROM (SELECT id,time_created,data,
                                 coalesce(json_extract(data,'$.tokens'),json_extract(data,'$.usage.tokens'),
                                          json_extract(data,'$.usage')) u
                          FROM {table} WHERE json_valid(data) AND {role}='assistant')
                """)


def copilot(root):
    yield from project(root.glob('*/events.jsonl'), """
        SELECT json_extract(?1,'$.id'), key, json_extract(?1,'$.timestamp'), key,
               json_extract(value,'$.usage.inputTokens'), json_extract(value,'$.usage.cacheReadTokens'),
               json_extract(value,'$.usage.outputTokens'), json_extract(value,'$.usage.reasoningTokens'),
               json_extract(value,'$.usage.totalTokens'), json_extract(value,'$.usage.cacheWriteTokens')
        FROM json_each(?1,'$.data.modelMetrics') WHERE json_extract(?1,'$.type')='session.shutdown'
    """)


def gemini(root):
    files = (p for p in root.glob('*/chats/session-*.json*')
             if p.suffix in ('.json', '.jsonl') and p.resolve().is_relative_to(root.resolve()))
    yield from project(files, """
        SELECT json_extract(value,'$.id'), 0, json_extract(value,'$.timestamp'),
               json_extract(value,'$.model'), json_extract(value,'$.tokens.input'),
               json_extract(value,'$.tokens.cached'), json_extract(value,'$.tokens.output'),
               json_extract(value,'$.tokens.thoughts'), json_extract(value,'$.tokens.total'),
               json_extract(value,'$.tokens.tool')
        FROM json_each(coalesce(json_extract(?1,'$.messages'), json_array(json(?1))))
        WHERE json_extract(value,'$.type')='gemini'
    """)


ADAPTERS = {
    'zcode': ('.zcode/cli', zcode),
    'opencode': ('.local/share/opencode', opencode),
    'copilot': ('.copilot/session-state', copilot),
    'gemini': ('.gemini/tmp', gemini),
}


def collect(agent, roots):
    unique, attempts = {}, {}
    for root in roots:
        for key, attempt, when, model, inp, cache, out, thought, total, write in ADAPTERS[agent][1](root):
            when = stamp(when)
            cache, thought, write = cache or 0, thought or 0, write or 0
            if not when or not all(type(x) is int and x >= 0 for x in (inp, cache, out, thought, write)):
                continue
            if agent == 'copilot':
                # Shutdown metrics include both cache buckets in inputTokens.
                inp = max(0, inp - cache - write)
            if agent == 'zcode':
                # Most SDKs report both cache buckets inside input. Some report net input.
                if total not in (inp + out + cache + write, inp + out + cache + write + thought):
                    inp = max(0, inp - cache - write)
            if agent == 'gemini':
                inp = max(0, inp - cache)
                inp, write = inp + write, 0
            # Some providers include reasoning in output. Trust the recorded total.
            base = inp + cache + out + write
            if thought and (total == base + thought or total is None and agent in ('gemini', 'opencode')):
                out += thought
            model = model_name(model)
            row = Usage(when, model, inp, cache, out, cache_write=write, reasoning=min(thought, out))
            if not row.total:
                continue
            if agent == 'zcode' and key:
                # A logical request can have several completed retry records.
                rank = (attempt if type(attempt) is int else 0, when)
                if key in attempts and attempts[key] > rank:
                    continue
                attempts[key] = rank
                attempt = None
            unique[(key or ('anonymous', len(unique)), attempt)] = row
    return tuple(unique.values())
