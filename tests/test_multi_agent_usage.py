import hashlib
import json
import os
import sys
from datetime import datetime
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Event
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
from nx.agent_quota import AgentQuota, parse_quota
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

    def test_all_agent_parsers_and_deduplication(self):
        self.fixture()
        result = self.collector.report(7, today=TODAY)
        self.assertEqual(result['available'], dict.fromkeys(self.roots, True))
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


class PricingAndQuotaTests(unittest.TestCase):
    def test_currency_cache_and_unpriced_routing(self):
        amounts = 1_000_000, 1_000_000, 1_000_000
        usd = estimate('codex', [Usage(0, 'gpt-5.4', *amounts)])
        unknown = Usage(0, 'deepseek-v4-flash', *amounts, provider='third-party')
        cny = estimate('dsh', [Usage(0, 'deepseek-v4-flash', *amounts, provider='deepseek'), unknown])
        self.assertEqual((usd['amount'], cny['amount'], cny['pricing_status']), ('17.75', '10.04', 'partial'))
        self.assertEqual(estimate('dsh', [unknown])['pricing_status'], 'unpriced')
        self.assertEqual([v['amount'] for v in combine_costs([usd, cny])], ['17.75', '10.04'])
        claude = Usage(0, 'claude-sonnet-4-6', 0, 0, 0, cache_write=1_000_000, cache_write_hour=1_000_000)
        self.assertEqual(estimate('claude', [claude])['amount'], '9.75')

    def test_quota_parse_and_background_ttl(self):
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
            self.assertEqual(launch.call_args.kwargs['timeout'], 9)
            self.assertEqual(launch.call_count, 1)
        with patch('nx.agent_quota.shutil.which', return_value=None):
            offline = AgentQuota()
            offline._update()
            self.assertIsNone(offline.read())
