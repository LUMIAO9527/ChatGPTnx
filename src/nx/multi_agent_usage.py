"""Read local token counters and expose aggregate-only usage data."""
from collections import defaultdict
from contextlib import contextmanager
import sqlite3
from datetime import date, datetime, timedelta
from decimal import Decimal, ROUND_HALF_UP
import hashlib
import io
import json
import os
from pathlib import Path
from threading import Lock
from time import monotonic

from .agent_quota import AgentQuota, BackgroundSnapshot
from .dsh_balance import DshBalance
from .local_agents import ADAPTERS, Usage, collect
from .zcode_quota import ZcodeQuota
from .pricing import DEEPSEEK, estimate, model_name
from .storage import timestamp

try:
    import zstandard
except ImportError:
    zstandard = None

LOG_ERRORS = (OSError, ValueError, EOFError) + ((zstandard.ZstdError,) if zstandard else ())
LOG_AGENTS = ('codex', 'antigravity', 'dsh', 'claude')
AGENTS = (*LOG_AGENTS, *ADAPTERS)
LOCAL_NAMES = {**dict.fromkeys(ADAPTERS, '本机用量'), 'antigravity': '本机订阅账号', 'dsh': '本机账号', 'claude': '本机账号'}


def obj(value):
    return value if isinstance(value, dict) else {}


def number(value):
    return type(value) is int and value >= 0


def counts(data, *keys):
    values = tuple(data.get(k, 0) for k in keys)
    return values if all(number(v) for v in values) else None


def events(lines, marker):
    for line in lines:
        if not any(key in line for key in marker):
            continue
        try:
            value = json.loads(line)
        except (ValueError, RecursionError):
            continue
        if isinstance(value, dict):
            yield value


def codex_usage(lines):
    previous = (0, 0, 0, 0)
    model, owner = model_name(None), ''
    keys = ('input_tokens', 'cached_input_tokens', 'output_tokens', 'total_tokens')
    for event in events(lines, ('session_meta', 'turn_context', 'token_count')):
        payload = obj(event.get('payload'))
        kind = event.get('type')
        if kind == 'session_meta':
            subject, workspace = payload.get('user_id'), payload.get('account_id')
            if all(isinstance(k, str) and k and '|' not in k for k in (subject, workspace)):
                owner = hashlib.sha256(f'{subject}|{workspace}'.encode()).hexdigest()
        elif kind == 'turn_context':
            model = model_name(payload.get('model'))
        elif kind == 'event_msg' and payload.get('type') == 'token_count':
            info = obj(payload.get('info'))
            total = counts(obj(info.get('total_token_usage')), *keys)
            last = counts(obj(info.get('last_token_usage')), *keys)
            if total is None or total == previous:
                continue
            delta = tuple(a - b for a, b in zip(total, previous))
            previous = total
            if not last or (delta != last and all(n >= 0 for n in delta)):
                continue
            inp, cache, out, all_tokens = last
            stamp = timestamp(event.get('timestamp'))
            if stamp is not None and cache <= inp and inp + out == all_tokens and all_tokens:
                yield (), Usage(stamp, model, inp - cache, cache, out, owner=owner)


def dsh_usage(lines):
    model, provider, session = model_name(None), '', None
    committed = {}
    for event in events(lines, ('"session"', 'request/context', 'model/selection', 'assistant/message')):
        data = obj(event.get('data'))
        kind = event.get('type')
        if kind == 'session' and isinstance(event.get('id'), str):
            session = event['id']
        if kind in ('request/context', 'model/selection'):
            model = model_name(data.get('model'))
            provider = data.get('provider', '')
        if kind != 'assistant/message':
            continue
        raw = obj(data.get('usage'))
        vals = counts(raw, 'inputTokens', 'cacheReadTokens', 'outputTokens')
        time_ms = event.get('time')
        stamp = timestamp(time_ms / 1000) if number(time_ms) else timestamp(time_ms)
        if vals is None or stamp is None or not sum(vals) or sum(vals) != raw.get('totalTokens', sum(vals)):
            continue
        row = Usage(stamp, model_name(data.get('model', model)), *vals, provider=data.get('provider', provider))
        key = data.get('turn'), data.get('step')
        if all(type(part) in (int, str) for part in key):
            committed[key] = row
        else:
            yield (), row
    for (turn, step), row in committed.items():
        key = (('session-step', session, turn, step),) if session else ()
        yield key, row


def antigravity_usage(lines):
    for event in events(lines, ('cache_read_tokens', 'total_tokens')):
        # Exported transcripts contain completed model steps alongside checkpoints.
        if event.get('type') != 'PLANNER_RESPONSE' or event.get('status') != 'DONE' or event.get('source') != 'MODEL':
            continue
        vals = counts(event, 'input_tokens', 'cache_read_tokens', 'output_tokens')
        if vals is None or not sum(vals):
            continue
        inp, cache, out = vals
        if event.get('total_tokens') == inp + out and cache <= inp:
            inp -= cache
        elif event.get('total_tokens', sum(vals)) != sum(vals):
            continue
        raw_date = event.get('created_at')
        row = Usage(timestamp(raw_date), model_name(event.get('model')), inp, cache, out)
        # Orca and brain can export the same step into multiple transcript files.
        step = event.get('step_index')
        key = ('step', raw_date, step, row) if row.stamp and number(step) else None
        yield (key,) if key else (), row


def claude_usage(lines):
    for event in events(lines, ('"usage"',)):
        if event.get('type') != 'assistant':
            continue
        message = obj(event.get('message'))
        raw = obj(message.get('usage'))
        vals = counts(raw, 'input_tokens', 'cache_read_input_tokens', 'output_tokens', 'cache_creation_input_tokens')
        stamp = timestamp(event.get('timestamp'))
        if vals is None or stamp is None or not sum(vals):
            continue
        inp, cache, out, written = vals
        detail = obj(raw.get('cache_creation'))
        hour = detail.get('ephemeral_1h_input_tokens', 0)
        hour = hour if number(hour) and hour <= written else 0
        keys = tuple((kind, key) for kind, key in (('message', message.get('id')), ('request', event.get('requestId')))
                     if isinstance(key, str) and key)
        yield keys, Usage(stamp, model_name(message.get('model')), inp, cache, out,
                          cache_write=written - hour, cache_write_hour=hour)


@contextmanager
def open_log(path):
    if path.suffix in ('.zst', '.zstd'):
        if zstandard is None:
            yield ()
            return
        with path.open('rb') as raw:
            with io.TextIOWrapper(zstandard.ZstdDecompressor().stream_reader(raw),
                                  encoding='utf-8', errors='replace') as lines:
                yield lines
    else:
        with path.open(encoding='utf-8-sig', errors='replace') as stream:
            if path.suffix == '.json':
                try:
                    value = json.load(stream)
                except (ValueError, RecursionError):
                    value = []
                rows = value if isinstance(value, list) else obj(value).get('steps', [value])
                yield (json.dumps(row) for row in rows) if isinstance(rows, list) else ()
            else:
                yield stream


def identity(path, stat):
    return (stat.st_dev, stat.st_ino) if stat.st_ino else os.path.normcase(os.path.realpath(path))


def log_files(roots, accepts):
    pending, visited = list(roots), set()
    while pending:
        path = pending.pop()
        try:
            key = identity(path, path.stat())
            if key in visited:
                continue
            if path.is_dir():
                visited.add(key)
                pending.extend(path.iterdir())
            elif accepts(path):
                yield key, path
        except (OSError, RuntimeError):
            continue


def deduplicate(rows):
    """Link repeated Claude request and message IDs even when one row has only one ID."""
    keys, unique = {}, {}
    for ids, row in rows:
        if not ids:
            yield row
            continue
        matches = {id(keys[key]): keys[key] for key in ids if key in keys}
        group = [set(ids), row]
        for old in matches.values():
            group[0].update(old[0])
            if (old[1].output, old[1].total) > (group[1].output, group[1].total):
                group[1] = old[1]
            unique.pop(id(old))
        unique[id(group)] = group
        keys.update((key, group) for key in group[0])
    yield from (group[1] for group in unique.values())


def local_window(records, start, end):
    def eligible(row):
        if row.stamp is None:
            return start is None
        day = datetime.fromtimestamp(row.stamp).date()
        return day <= end and (start is None or start <= day)

    return [row for row in records if eligible(row)]


def estimates(agent, records):
    if agent not in ADAPTERS:
        return [estimate(agent, records)] if records else []
    # DeepSeek prices use CNY. Keep those separate from USD reference rates.
    cny, usd = [], []
    for row in records:
        (cny if row.model in DEEPSEEK else usd).append(row)
    return [estimate(agent, group, currency=currency)
            for currency, group in (('USD', usd), ('CNY', cny)) if group]


def top_models(models):
    return [{'name': name, 'tokens': str(value)}
            for name, value in sorted(models.items(), key=lambda entry: (-entry[1], entry[0]))[:5]]


def summarize(agent, records):
    models, daily = defaultdict(int), defaultdict(int)
    inp = cached = out = undated = 0
    for row in records:
        inp += row.input + row.cache_write + row.cache_write_hour
        cached += row.cached
        out += row.output
        models[row.model] += row.total
        if row.stamp is None:
            undated += row.total
        else:
            daily[datetime.fromtimestamp(row.stamp).date().isoformat()] += row.total
    return {
        'tokens': str(inp + cached + out) if records else None,
        'reasoning': str(sum(r.reasoning for r in records)), 'input': str(inp), 'cached': str(cached), 'output': str(out), 'undated': str(undated),
        'cache_rate': cached / (inp + cached) if inp + cached else None,
        'models': top_models(models),
        'daily': [{'date': day, 'tokens': str(value), 'complete': True} for day, value in sorted(daily.items())],
        'costs': estimates(agent, records),
    }


def combine_costs(costs):
    merged = []
    for currency in ('USD', 'CNY'):
        entries = [c for c in costs if c['currency'] == currency]
        if not entries:
            continue
        amounts = [Decimal(c['millionth_amount']) for c in entries if c['millionth_amount'] is not None]
        missing = sorted({m for c in entries for m in c['unpriced_models']})
        merged.append({
            'currency': currency,
            'amount': str((sum(amounts) / 1_000_000).quantize(Decimal('.01'), ROUND_HALF_UP)) if amounts else None,
            'pricing_status': ('partial' if amounts else 'unpriced') if missing else 'priced',
            'unpriced_models': missing,
        })
    return merged


def combine_activity(report, activity, *, days, account=None):
    """Build the public projection without carrying the legacy cache payload."""
    from .usage import aggregate

    rows = list(report['rows'])
    device = report.get('device_usage')
    if device and not account:
        rows.append(dict(device, name='本机合计', device_total=True))
    daily = {}
    costs = [cost for row in rows for cost in row['costs']]

    def add_daily(source):
        for day in source:
            entry = daily.setdefault(day['date'], [0, True])
            entry[0] += int(day['tokens'])
            entry[1] &= day['complete']

    for row in rows:
        add_daily(row['daily'])
    if activity is not None:
        codex_rows = []
        report['available']['codex'] |= bool(activity['rows'])
        for index, row in enumerate(activity['rows'], 1):
            key = hashlib.sha256(('usage:' + row['email'].casefold()).encode()).hexdigest()
            if account is not None and account != key:
                continue
            scope = aggregate([row], {row['email']: row['usage']}, days=days, now=activity['generated_at'])
            details = report['stats'].get('codex_accounts', {}).get(row['identity_key'], {})
            codex_rows.append({
                **details, 'id': key, 'name': f'Codex 账号 {index}', 'platform': 'codex',
                'archived': row['archived'], 'lifetime_tokens': row['tokens'] if row['included'] else None,
                'tokens': (scope['total_tokens'] if days == 'all' else scope['period']['recorded_tokens'])
                if account else ((row['tokens'] if row['included'] else None) if days == 'all' else row['period_tokens']),
                'daily': scope['daily'],
            })
        if account:
            for row in codex_rows:
                add_daily(row['daily'])
                costs.extend(row.get('costs', ()))
        else:
            add_daily(activity['daily'])
            costs.extend(report['stats'].get('codex', {}).get('costs', ()))
        rows.extend(codex_rows)
    rows.sort(key=lambda row: int(row['tokens']) if row['tokens'] is not None else -1, reverse=True)
    recorded = [int(row['tokens']) for row in rows if row['tokens'] is not None]
    return {'available': report['available'], 'rows': rows, 'total_tokens': str(sum(recorded)) if recorded else None,
            'costs': combine_costs(costs),
            'daily': [{'date': day, 'tokens': str(tokens), 'complete': complete}
                      for day, (tokens, complete) in sorted(daily.items())]}


class UsageCache(BackgroundSnapshot):
    """One scan produces all selectable periods. Persist aggregates only."""
    def __init__(self, collector, path, log):
        super().__init__(path=path, log=log)
        self.collector = collector

    def refresh(self):
        collector = self.collector
        with collector.lock:
            collector._scan()
            collector.checked = monotonic()
            records = collector.records
        end = date.today()
        reports = {str(days): collector.aggregate(records, days, end, 'all', None)
                   for days in (30, 7, 180, 'all')}
        self.publish(reports)


def with_sources(report, quota, balance, platform='all', account=None, plan=None):
    available = {**dict.fromkeys(AGENTS, False), **report['available']}
    available['zcode'] |= bool(plan)
    available['antigravity'] |= bool(quota)
    available['dsh'] |= bool(balance and (balance.get('route') in ('custom', 'official', 'tsinghua') or balance.get('wallet_id')))
    rows = []
    for agent in LOCAL_NAMES:
        if platform not in ('all', agent) or not available[agent]:
            continue
        row = next((r for r in report['rows'] if r['platform'] == agent), None)
        if not row:
            row = dict(summarize(agent, []), platform=agent, id=agent, name=LOCAL_NAMES[agent],
                       lifetime_tokens=None, cumulative_only=False)
        if agent == 'antigravity' and quota:
            if quota.get('accounts'):
                # The device transcript has no owner. Count it once in the
                # platform totals and keep each subscription's quota separate.
                for entry in quota['accounts']:
                    if account is None or account == entry['id']:
                        rows.append(dict(summarize(agent, []), platform=agent, **entry,
                                         quota=quota['snapshots'].get(entry['id']), lifetime_tokens=None))
                if account is None or any(r['id'] == account for r in rows):
                    report = {**report, 'device_usage': row}
                continue
            if quota.get('groups'):
                row = dict(row, quota={k: quota[k] for k in ('groups', 'updated_at')})
        elif agent == 'zcode' and plan:
            row = dict(row, quota=plan)
        elif agent == 'dsh' and balance:
            fields = ('route', 'balances', 'updated_at', 'wallets', 'wallet_status', 'wallet_at')
            row = dict(row, **{k: balance[k] for k in fields if k in balance})
        if account in (None, agent):
            rows.append(row)
    return {**report, 'available': available, 'rows': rows}


class MultiAgentUsage:
    def __init__(self, codex_home=None, *, roots=None, quota=None, data=None, log=None):
        home = Path.home()
        appdata = os.getenv('APPDATA')
        orca = Path(appdata) / 'orca' if appdata else None
        homes = {home / '.codex'}
        homes.update(Path(p).expanduser() for p in (codex_home, os.getenv('CODEX_HOME')) if p)
        self.roots = roots if roots is not None else {
            'codex': [p / n for p in sorted(homes) for n in ('sessions', 'archived_sessions')] + ([orca] if orca else []),
            'antigravity': [home / '.gemini' / 'antigravity' / 'brain'] + ([orca / 'agy-sessions'] if orca else []),
            **{name: [home / path] for name, (path, _) in ADAPTERS.items()},
            'dsh': [home / '.dsh' / 'sessions'], 'claude': [home / '.claude' / 'projects'],
        }
        self.lock = Lock()
        self.quota = quota if quota is not None else AgentQuota(path=data and data / 'agent-quota.json', log=log)
        self.plan = ZcodeQuota((home if roots is None else data) / '.zcode/v2/coding-plan-cache.json',
                               path=data / 'zcode-quota.json', log=log) if data and 'zcode' in self.roots else None
        self.balance = DshBalance(home=None if roots is None else data / '.dsh',
                                  path=data / 'dsh-balance.json', log=log) if data else None
        self.reports = UsageCache(self, data / 'agent-usage.json', log) if data else None
        self.cache = {}
        self.records = {}
        self.checked = float('-inf')

    def _scan(self):
        def accepts(agent, path):
            if agent == 'codex':
                return path.match('rollout-*.jsonl')
            if agent == 'antigravity':
                return path.suffix in ('.jsonl', '.json')
            return path.suffix == '.jsonl' or agent == 'dsh' and path.suffix in ('.zst', '.zstd')

        updated, records = {}, {}
        for agent, parse in zip(LOG_AGENTS, (codex_usage, antigravity_usage, dsh_usage, claude_usage)):
            def files():
                for key, path in log_files(self.roots.get(agent, ()), lambda p: accepts(agent, p)):
                    key = agent, key
                    if key in updated:
                        continue
                    cached = self.cache.get(key)
                    try:
                        stat = path.stat()
                        revision = stat.st_mtime_ns, stat.st_size
                        if cached is None or cached[0] != revision:
                            with open_log(path) as lines:
                                cached = revision, tuple(parse(lines))
                    except LOG_ERRORS:
                        if cached is None:
                            continue
                    updated[key] = cached
                    yield from cached[1]
            records[agent] = tuple(deduplicate(files()))
        for agent in ADAPTERS:
            try:
                records[agent] = collect(agent, self.roots.get(agent, ()))
            except (sqlite3.Error, OSError):
                records[agent] = self.records.get(agent, ())
        self.cache, self.records = updated, records

    def cached_report(self, days=30, platform='all', force=False):
        quota = self.quota.read(force and platform in ('all', 'antigravity'))
        balance = self.balance.read(force and platform in ('all', 'dsh'))
        reports = self.reports.read(force) or {}
        report = reports.get(str(days))
        if not report:
            # First install: cheap directory checks while transcripts are scanned.
            available = {a: a not in ADAPTERS and any(p.is_dir() for p in self.roots.get(a, ())) for a in AGENTS}
            report = dict(available=available, rows=[], stats={}, costs=[])
        plan = self.plan.read(force and platform in ('all', 'zcode')) if self.plan else None
        snapshot = with_sources(report, quota, balance, plan=plan)
        snapshot['pending'] = any(source.pending for source in (self.reports, self.quota, self.balance, self.plan) if source)
        return snapshot

    def report(self, days=30, platform='all', account=None, *, force=False, today=None):
        if platform not in ('all', *AGENTS) or account is not None and not isinstance(account, str):
            raise ValueError('Invalid usage scope')
        days = days if days in (7, 30, 180, 'all') else 30
        end = today or date.today()
        quota = self.quota.read(force and platform in ('all', 'antigravity'))
        with self.lock:
            if force or monotonic() - self.checked >= 60:
                self._scan()
                self.checked = monotonic()
            records = self.records
        balance = self.balance.read(force and platform in ('all', 'dsh')) if self.balance else None
        report = self.aggregate(records, days, end, platform, account)
        plan = self.plan.read(force and platform in ('all', 'zcode')) if self.plan else None
        return with_sources(report, quota, balance, platform, account, plan)

    @staticmethod
    def aggregate(records, days, end, platform, account):
        start = None if days == 'all' else end - timedelta(days=days - 1)
        availability = {a: bool(records[a]) for a in AGENTS}
        rows, stats, models = [], {}, defaultdict(int)
        for agent in AGENTS:
            if platform not in ('all', agent):
                continue
            selected = local_window(records[agent], start, end)
            if platform == 'all' and account is None:
                for row in selected:
                    models[row.model] += row.total
            if agent == 'codex':
                stats[agent] = summarize(agent, selected if account is None else [r for r in selected if r.owner == account])
                if account is None:
                    owned = defaultdict(list)
                    for row in selected:
                        if row.owner:
                            owned[row.owner].append(row)
                    stats['codex_accounts'] = {k: summarize(agent, v) for k, v in owned.items()}
            elif availability[agent]:
                row = summarize(agent, selected)
                cumulative_only = bool(records[agent]) and all(r.stamp is None for r in records[agent])
                row.update(platform=agent, id=agent, name=LOCAL_NAMES[agent],
                           lifetime_tokens=str(sum(r.total for r in records[agent])) if records[agent] else None,
                           cumulative_only=cumulative_only)
                if cumulative_only and not selected:
                    row['cumulative'] = summarize(agent, records[agent])
                rows.append(row)
        if models:
            stats['models'] = top_models(models)
        return {'available': availability, 'rows': rows, 'stats': stats,
                'costs': combine_costs([cost for row in [*rows, stats.get('codex', {})] for cost in row.get('costs', [])])}
