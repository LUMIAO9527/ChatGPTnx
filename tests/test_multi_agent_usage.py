import hashlib
import json
import os
import subprocess
import sys
from datetime import datetime
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Event
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
from nx.agent_quota import AgentQuota, account_key, accounts_from_orca, discover, executable, parse_quota
from nx.dsh_balance import DshBalance, route
from nx.core import Service
from nx.multi_agent_usage import MultiAgentUsage, Usage, combine_costs, zstandard
from nx.pricing import estimate
from nx.usage import SOURCE, aggregate

NOON = datetime(2026, 12, 12, 12).astimezone()
STAMP = NOON.isoformat()
TODAY = NOON.date()
EPOCH = int(NOON.timestamp())
QUOTAS = {
    'status': 'SUCCESS', 'command': {'data': {'groups': [
        {'name': 'Gemini Models', 'buckets': [
            {'window': 'weekly', 'remaining_fraction': .25, 'reset_time': STAMP},
            {'window': '5h', 'remaining_fraction': 1},
        ]},
        {'name': 'Claude and GPT models', 'buckets': [{'window': '5h', 'remaining_fraction': .05}]},
    ]}},
}


class UsageParserTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.roots = {name: [self.root / name] for name in ('codex', 'antigravity', 'claude', 'dsh')}
        for path, in self.roots.values():
            path.mkdir()
        self.collector = MultiAgentUsage(roots=self.roots, quota=Mock(**{'read.return_value': None}))

    def write(self, agent, filename, *events, compressed=False):
        path = self.roots[agent][0] / filename
        data = b''.join(json.dumps(row).encode() + b'\n' for row in events)
        path.write_bytes(zstandard.ZstdCompressor().compress(data) if compressed else data)
        return path

    def fixture(self):
        traffic = {'input_tokens': 80, 'cached_input_tokens': 50, 'output_tokens': 20, 'total_tokens': 100}
        tick = {'type': 'event_msg', 'timestamp': STAMP, 'payload': {
            'type': 'token_count', 'info': {'last_token_usage': traffic, 'total_token_usage': traffic},
        }}
        path = self.write('codex', 'rollout-test.jsonl',
                          {'type': 'session_meta', 'payload': {'account_id': 'workspace', 'user_id': 'subject'}},
                          {'type': 'turn_context', 'payload': {'model': 'gpt-5.4'}}, tick, tick)
        os.link(path, path.with_name('rollout-copy.jsonl'))
        step = {'type': 'PLANNER_RESPONSE', 'status': 'DONE', 'source': 'MODEL',
                'input_tokens': 20, 'cache_read_tokens': 60, 'output_tokens': 30, 'created_at': STAMP,
                'step_index': 0, 'model': 'gemini-3.1-flash-lite', 'content': 'TOP SECRET', 'source_path': 'X:/private'}
        path = self.write('antigravity', 'transcript.jsonl', step, {**step, 'status': 'CANCELED'})
        os.link(path, path.with_name('mirror.jsonl'))
        self.write('antigravity', 'transcript_full.jsonl', step)
        request = {'type': 'request/context', 'data': {'model': 'deepseek-v4-flash', 'provider': 'deepseek'}}
        answer = {'type': 'assistant/message', 'time': EPOCH * 1000, 'data': {
            'turn': 1, 'step': 0, 'usage': {'inputTokens': 5, 'cacheReadTokens': 10, 'outputTokens': 15, 'totalTokens': 30},
        }}
        self.write('dsh', 'one.jsonl', request, answer, answer)
        for suffix in ('.zst', '.zstd'):
            self.write('dsh', 'two'+suffix, {'type': 'session', 'id': 'same-session'},
                       request, answer, answer, compressed=True)
        message = {'type': 'assistant', 'timestamp': STAMP, 'requestId': 'private-request',
                   'message': {'id': 'private-message', 'model': 'claude-sonnet-4-6', 'content': 'SECRET PROMPT',
                               'usage': {'input_tokens': 2, 'cache_read_input_tokens': 3,
                                         'cache_creation_input_tokens': 4, 'output_tokens': 5}}}
        self.write('claude', 'one.jsonl', message)
        final = {**message['message'], 'usage': {**message['message']['usage'], 'output_tokens': 8}}
        self.write('claude', 'two.jsonl', {**message, 'message': final}, {**message, 'message': final})

    def test_disk_cache_precedes_scan_and_retains_archived_codex(self):
        self.fixture()
        path = self.roots['codex'][0] / 'rollout-test.jsonl'
        archived = path.parent / 'archived_sessions'
        archived.mkdir()
        path.rename(archived / path.name)
        (path.parent / 'rollout-copy.jsonl').unlink()
        first = MultiAgentUsage(roots=self.roots, data=self.root)
        first.reports.refresh()
        first.balance.publish({'route': 'custom'})
        first.quota.publish({'version': 2, 'accounts': accounts_from_orca(ORCA)[0], 'snapshots': {}})
        second = MultiAgentUsage(roots=self.roots, data=self.root)
        with patch('nx.agent_quota.Thread') as thread:
            report = second.cached_report('all')
            self.assertEqual(thread.call_count, 3)
            self.assertEqual(second.records, {})
        self.assertTrue(all(report['available'][agent] for agent in self.roots))
        self.assertEqual(report['stats']['codex']['tokens'], '100')
        self.assertEqual(report['device_usage']['tokens'], '110')
        self.assertEqual([r['tokens'] for r in report['rows']], [None, None, '60', '17'])
        self.assertNotIn('TOP SECRET', json.dumps(report))
        self.assertNotIn('alpha@example', json.dumps(report))

    def test_official_route_and_balance_are_filtered(self):
        desktop = self.root / 'profiles/desktop'
        desktop.mkdir(parents=True)
        config = desktop / 'cordis.patch.yml'
        config.write_text('- name: "@deepseek-ai/dsh-agent-default-model"\n  config: {provider: deepseek}')
        credentials = self.root / '.credentials.yaml'
        credentials.write_text('refs: {DEEPSEEK_API_KEY: sk-test-only}')
        balance = DshBalance(path=self.root / 'balance.json')
        with patch.dict(os.environ, {'USERPROFILE': str(self.root), 'HOME': str(self.root)}, clear=True), \
             patch('nx.dsh_balance.HTTPSConnection') as connection:
            self.assertEqual(route(self.root), ('official', 'sk-test-only'))
            response = connection.return_value.getresponse.return_value
            response.status = 200
            response.read.return_value = json.dumps({'balance_infos': [
                dict(currency='CNY', total_balance='2.00'), dict(currency='USD', total_balance='3.50'),
                dict(currency='CNY', total_balance='invalid'), dict(currency='EUR', total_balance='1')]})
            with patch('nx.dsh_balance.route', return_value=route(self.root)):
                balance.refresh()
                self.assertEqual([b['amount'] for b in balance.result['balances']], ['2.00', '3.50'])
                connection.return_value.request.assert_called_once_with(
                    'GET', '/user/balance', headers={'Authorization': 'Bearer sk-test-only'})
                self.assertNotIn('sk-test-only', balance.path.read_text())
                response.status = 503
                with self.assertLogs('nx.agent_quota', level='WARNING'):
                    balance._update()
                self.assertEqual(len(balance.result['balances']), 2)
            config.write_text('- name: "@deepseek-ai/dsh-agent-default-model"\n  config: {provider: campus}')
            with patch('nx.dsh_balance.route', return_value=route(self.root)):
                balance.refresh()
            self.assertEqual(balance.result, {'route': 'custom', 'wallet_status': 'signed-out'})
            self.assertEqual(connection.call_count, 2)

    def test_all_agent_parsers_and_deduplication(self):
        self.fixture()
        result = self.collector.report(7, today=TODAY)
        self.assertEqual({a for a,v in result['available'].items() if v}, set(self.roots))
        stats = result['stats']['codex']
        self.assertEqual([stats[k] for k in ('tokens', 'input', 'cached', 'output')], ['100', '30', '50', '20'])
        self.assertEqual(stats['cache_rate'], .625)
        rows = {row['platform']: row for row in result['rows']}
        self.assertEqual([rows[p]['tokens'] for p in ('antigravity', 'dsh', 'claude')], ['110', '60', '17'])
        self.assertEqual(rows['claude']['input'], '6')
        self.assertTrue(all(len(row['daily']) == 1 for row in rows.values()))
        owner = hashlib.sha256(b'subject|workspace').hexdigest()
        self.assertEqual(self.collector.report(7, 'codex', owner, today=TODAY)['stats']['codex']['tokens'], '100')
        self.assertIsNone(self.collector.report(7, 'codex', 'other', today=TODAY)['stats']['codex']['tokens'])

    def test_undated_activity_stays_out_of_range_totals_and_charts(self):
        path = self.write('antigravity', 'transcript.jsonl', {
            'type': 'PLANNER_RESPONSE', 'status': 'DONE', 'source': 'MODEL',
            'input_tokens': 10, 'cache_read_tokens': 4, 'output_tokens': 3, 'total_tokens': 13, 'model': 'gemini-4-neon-high',
        })
        before = self.collector.report(7, 'antigravity', 'antigravity', today=TODAY)
        row = before['rows'][0]
        self.assertEqual(row['lifetime_tokens'], '13')
        self.assertEqual(row['daily'], [])
        self.assertIsNone(row['tokens'])
        self.assertTrue(row['cumulative_only'])
        self.assertEqual(row['cumulative']['input'], '6')
        self.assertFalse(before['available']['claude'])
        path.unlink()
        self.assertEqual(self.collector.report(7, 'antigravity', today=TODAY)['rows'], before['rows'])
        self.assertEqual(self.collector.report(7, 'antigravity', force=True, today=TODAY)['rows'], [])

    def test_public_scope_preserves_codex_tokens_and_sanitizes_raw_activity(self):
        self.fixture()
        emails = [f'private{i}@domain.test' for i in range(26)]
        accounts = [{'email': email, 'identity_key': f'identity{i}', 'alias': email} for i, email in enumerate(emails)]
        usage = {a['email']: {'ok': True, 'source': SOURCE, 'identity_key': a['identity_key'],
                 'summary': {'lifetimeTokens': '100000000'}, 'fetched_at': EPOCH, 'err': 'C:/sensitive',
                 'dailyUsageBuckets': [{'startDate': TODAY.isoformat(), 'tokens': '200'}]} for a in accounts}
        activity = aggregate(accounts, usage, days='all', now=EPOCH)
        service = Service.__new__(Service)
        service.multi_agent_usage = self.collector
        service.read_usage_all = Mock(return_value=activity)
        report = self.collector.report
        with patch.object(self.collector, 'report', side_effect=lambda *args, **kw: report(*args, **kw, today=TODAY)):
            result = service.read_agent_usage('all')
            first = result['rows'][0]
            detail = service.read_agent_usage('all', 'codex', first['id'])
            dsh = service.read_agent_usage(7, 'dsh', 'dsh')
        self.assertEqual(len(result['rows']), 29)
        self.assertEqual(result['total_tokens'], '2600000187')
        self.assertEqual(result['daily'][0]['tokens'], '5387')
        self.assertEqual([cost['currency'] for cost in result['costs']], ['USD', 'CNY'])
        result_text = json.dumps(result)
        for secret in ('@domain.test', 'TOP SECRET', 'SECRET PROMPT', 'private-request', 'C:/sensitive', 'X:/private'):
            self.assertNotIn(secret, result_text)
        self.assertEqual(len(detail['rows']), 1)
        self.assertEqual(detail['total_tokens'], '100000000')
        self.assertEqual(dsh['total_tokens'], '60')


ORCA = dict(activeAccountId='id-one', accounts=[
    dict(id='id-one', email='alpha@example.test', subject='subject-one'),
    dict(id='id-two', email='beta@example.test', subject='subject-two'),
])


class PricingAndQuotaTests(unittest.TestCase):
    def test_antigravity_migrates_roster_and_discards_unverified_masked_aliases(self):
        roster = dict(ORCA, accounts=[*ORCA['accounts'],
            dict(id='renamed', email=' ALPHA@EXAMPLE.TEST ', subject='subject-one'),
            dict(id='email-only', email='Alpha@example.test'),
            dict(id='distinct', email='alphha@example.test', subject='subject-three')])
        accounts, aliases = accounts_from_orca(roster)
        key = accounts[0]['id']
        self.assertEqual(aliases['renamed'], key)
        self.assertEqual(aliases['email-only'], key)
        self.assertEqual(len(accounts), 3)
        self.assertEqual(accounts[0]['name'], accounts[2]['name'])
        self.assertNotEqual(key, accounts[2]['id'])
        self.assertTrue(accounts[0]['active'])
        old, orphan = account_key('renamed'), account_key('no-longer-listed')
        reading = dict(updated_at=10, groups=parse_quota(QUOTAS))
        with TemporaryDirectory() as temp:
            cache = Path(temp) / 'quota.json'
            cache.write_text(json.dumps({
                'accounts': [dict(accounts[0], id=old), dict(accounts[0], id=orphan)],
                'snapshots': {old: reading, orphan: dict(reading, updated_at=20)},
            }))
            quota = AgentQuota(path=cache)
            with patch('nx.agent_quota.Thread'):
                self.assertIsNone(quota.read())
            with patch('nx.agent_quota.discover', return_value=(accounts, aliases, {}, True)), \
                 patch('nx.agent_quota.executable', return_value=None):
                quota.refresh()
            saved = AgentQuota(path=cache)
            self.assertEqual(saved.result, dict(version=2, accounts=accounts, snapshots={key: reading}))

    def test_orca_returns_inactive_quota_with_original_read_time(self):
        limits = dict(antigravityAccounts=[dict(accountId='id-two', rateLimits=dict(
            status='ok', updatedAt=EPOCH * 1000, buckets=[
                dict(group='Gemini Models', windowMinutes=10080, usedPercent=100, resetsAt=EPOCH * 1000),
                dict(group='Claude and GPT models', windowMinutes=300, usedPercent=25),
            ]))], antigravityTarget=dict(runtime='wsl'))
        payload = dict(ok=True, result=dict(antigravity=ORCA, rateLimits=limits))
        with patch('nx.agent_quota.executable', return_value='orca'), \
             patch('nx.agent_quota.run_cli', return_value=json.dumps(payload).encode()) as launch:
            accounts, _, readings, local = discover()
            self.assertFalse(local)
            self.assertEqual(set(readings), {accounts[1]['id']})
            reading = readings[accounts[1]['id']]
            self.assertTrue(reading['stale'])
            self.assertEqual(reading['updated_at'], EPOCH)
            self.assertEqual([g['buckets'][0]['remaining_fraction'] for g in reading['groups']], [0, .75])
            AgentQuota().refresh()
            self.assertEqual([call.args for call in launch.call_args_list],
                             [('orca', 'account', 'list', '--json')] * 2)

    def test_mixed_routes_keep_currency_and_round_after_merge(self):
        from nx.multi_agent_usage import estimates
        one = Usage(0, 'deepseek-v4.1-flash', 3000, 0, 0, provider='tsinghua')
        two = Usage(0, 'deepseek-v4.1-flash', 3000, 0, 0, provider='third-party')
        gpt = Usage(0, 'gpt-6.3-astra', 1_000_000, 0, 0, provider='tsinghua')
        costs = combine_costs(estimates('dsh', [one, gpt]) + estimates('zcode', [two]))
        self.assertEqual([(c['currency'], c['amount_min'], c['amount_max']) for c in costs],
                         [('USD', '8.00', '8.00'), ('CNY', '0.01', '0.01')])
        with self.assertRaises(ValueError):
            estimate('dsh', [one, gpt])

    def test_currency_cache_and_unpriced_routing(self):
        amounts = 1_000_000, 1_000_000, 1_000_000
        usd = estimate('codex', [Usage(0, 'gpt-5.4', *amounts)])
        unknown = Usage(0, 'deepseek-unknown', *amounts, provider='third-party')
        cny = estimate('dsh', [Usage(0, 'deepseek-v4-flash', *amounts, provider='tsinghua'), unknown])
        self.assertEqual((usd['amount'], cny['amount'], cny['pricing_status']), ('17.75', '10.04', 'partial'))
        self.assertEqual((usd['amount_min'], usd['amount_max']), ('17.75', '17.75'))
        self.assertEqual((cny['amount_min'], cny['amount_max']), ('5.02', '10.04'))
        r1 = estimate('zcode', [Usage(0, 'deepseek-r1-w8a8', *amounts)])
        self.assertEqual(combine_costs([r1, cny])[0]['amount_min'], '10.27')
        for model in ('glm-5.3-flash', 'gemini-4-neon-high', 'qwen3.8-27b', 'gpt-6.3-astra'):
            self.assertEqual(estimate('dsh', [Usage(0, model, *amounts)])['pricing_status'], 'priced')
        self.assertEqual(estimate('dsh', [unknown])['pricing_status'], 'unpriced')
        self.assertEqual([v['amount'] for v in combine_costs([usd, cny])], ['17.75', '10.04'])
        claude = Usage(0, 'claude-sonnet-4-6', 0, 0, 0, cache_write=1_000_000, cache_write_hour=1_000_000)
        self.assertEqual(estimate('claude', [claude])['amount'], '9.75')

    def test_minimal_path_and_independent_snapshots(self):
        with TemporaryDirectory() as temp, patch.dict(os.environ, LOCALAPPDATA=temp), \
             patch('nx.agent_quota.shutil.which', return_value=None):
            path = Path(temp) / 'agy/bin/agy.exe'
            path.parent.mkdir(parents=True)
            path.touch()
            self.assertEqual(executable('agy'), str(path))
            cache = Path(temp) / 'quota.json'
            accounts, aliases = accounts_from_orca(ORCA)
            self.assertEqual([a['active'] for a in accounts], [True, False])
            changed = [{**a, 'active': not a['active']} for a in accounts]
            initial = accounts, aliases, {}, True
            switched = changed, aliases, {}, True
            quota = AgentQuota(path=cache)
            with patch('nx.agent_quota.discover', return_value=initial), \
                 patch('nx.agent_quota.run_cli', return_value=json.dumps(QUOTAS)):
                quota.refresh()
            first, second = [a['id'] for a in accounts]
            before = quota.result['snapshots'][first]
            with patch('nx.agent_quota.discover', return_value=switched), \
                 patch('nx.agent_quota.run_cli', return_value=json.dumps(QUOTAS).replace('0.25', '0.75')):
                quota.refresh()
            saved = AgentQuota(path=cache)
            self.assertEqual(saved.result['snapshots'][first], before)
            self.assertNotEqual(saved.result['snapshots'][second]['groups'], before['groups'])
            with patch('nx.agent_quota.discover', return_value=switched), \
                 patch('nx.agent_quota.run_cli', side_effect=subprocess.TimeoutExpired('private', 18)), \
                 self.assertLogs('nx.agent_quota', level='WARNING') as logs:
                saved._update()
            self.assertNotIn('private', str(logs.output))
            self.assertEqual(AgentQuota(path=cache).result, quota.result)
            with patch('nx.agent_quota.discover', side_effect=[switched, initial]), \
                 patch('nx.agent_quota.run_cli', return_value=json.dumps(QUOTAS)), \
                 self.assertLogs('nx.agent_quota', level='WARNING'):
                saved._update()
            self.assertEqual(saved.result, quota.result)

    @patch('nx.agent_quota.discover', return_value=([], {}, {}, True))
    def test_quota_parse_and_background_ttl(self, discover):
        groups = parse_quota(QUOTAS)
        self.assertEqual([g['name'] for g in groups], ['Gemini', 'Claude & GPT'])
        self.assertEqual(groups[0]['buckets'][0]['window'], '5h')
        self.assertIsNone(groups[0]['buckets'][0]['reset_time'])
        self.assertEqual(parse_quota({'status': 'ERROR'}), [])
        quota = AgentQuota()
        entered, proceed, done = Event(), Event(), Event()
        update = quota._update
        with patch.object(quota, '_update', side_effect=lambda: (update(), done.set())), \
             patch('nx.agent_quota.shutil.which', return_value='agy'), \
             patch('nx.agent_quota.subprocess.run') as launch:
            def call(*args, **kwargs):
                entered.set()
                proceed.wait(3)
                return type('Completed', (), {'stdout': json.dumps(QUOTAS).encode()})()

            launch.side_effect = call
            self.assertIsNone(quota.read())
            self.assertTrue(entered.wait(3))
            self.assertIsNone(quota.read(force=True))
            proceed.set()
            self.assertTrue(done.wait(3))
            self.assertEqual(quota.read()['groups'], groups)
            self.assertEqual(launch.call_args.args[0], ['agy', 'usage', '--json'])
            self.assertEqual(launch.call_args.kwargs['timeout'], 18)
            self.assertEqual(launch.call_count, 1)
        with patch('nx.agent_quota.executable', return_value=None):
            offline = AgentQuota()
            offline._update()
            self.assertIsNone(offline.read())
