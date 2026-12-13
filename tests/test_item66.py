import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'src'))
from nx.dsh_balance import DshBalance
from nx.local_agents import ADAPTERS, collect, database
from nx.multi_agent_usage import MultiAgentUsage
from nx.zcode_quota import ZcodeQuota, parse_limits


class LocalUsage(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.stamp = 1768000000000

    def write(self, filename, *records):
        path = self.root / filename
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text('\n'.join(map(json.dumps, records)), encoding='utf8')
        return path

    def db(self, name):
        path = self.root / name
        path.parent.mkdir(exist_ok=True)
        db = sqlite3.connect(path)
        self.addCleanup(db.close)
        db.execute('pragma journal_mode=wal')
        return db

    def test_wallet(self):
        self.write('profiles/desktop/cordis.patch.yml', [
            dict(name='@deepseek-ai/dsh-agent-default-model', config=dict(provider='tsinghua'))])
        def login(value):
            self.write('.credentials.yaml', dict(records={'deepseek-account-platform/default':
                dict(kind='grant', payload=dict(version=1, issuer='https://platform.deepseek.com', token=value))}))
        login('fixture-only')
        source = DshBalance(home=self.root, path=self.root / 'balance.json')
        with patch('nx.dsh_balance.HTTPSConnection') as http:
            response = http.return_value.getresponse.return_value
            response.status = 200
            response.read.return_value = json.dumps(dict(code=0, data=dict(biz_code=0, biz_data=dict(
                normal_wallets=[dict(currency='CNY', balance='0E-16')],
                bonus_wallets=[dict(currency='USD', balance='0')]))))
            source.refresh()
            self.assertEqual(source.result['route'], 'tsinghua')
            self.assertEqual([v['amount'] for v in source.result['wallets']], ['0','0'])
            self.assertNotIn('fixture-only', source.path.read_text())
            response.status = 503
            source.refresh()
            self.assertEqual(source.result['wallet_status'], 'failed')
            self.assertEqual(len(source.result['wallets']), 2)
            login('next')
            source.refresh()
            self.assertNotIn('wallets', source.result)
            response.status = 401
            source.refresh()
            self.assertEqual(source.result['wallet_status'], 'signed-out')
            self.write('.credentials.yaml', {})
            with patch('nx.agent_quota.Thread'):
                self.assertEqual(source.read(), dict(route='tsinghua', wallet_status='signed-out'))

    def test_logout_during_refresh_discards_response(self):
        self.write('.credentials.yaml', dict(records={'deepseek-account-platform/default':
            dict(kind='grant', payload=dict(version=1, issuer='https://platform.deepseek.com', token='fake'))}))
        service = DshBalance(home=self.root, path=self.root / 'balance.json')

        def logout(_):
            self.write('.credentials.yaml', {})
            return [dict(kind='normal', currency='CNY', amount='12.00')]

        with patch('nx.dsh_balance.wallets', side_effect=logout), patch.dict('os.environ', clear=True):
            service.refresh()
        self.assertEqual(service.result['wallet_status'], 'signed-out')
        self.assertNotIn('wallets', service.result)
        self.assertNotIn('fake', service.path.read_text())

    def test_zcode_wal_and_cache(self):
        db = self.db('db/db.sqlite')
        db.execute('''create table model_usage(logical_request_id,attempt_index,completed_at,model_id,
                    input_tokens,cache_read_input_tokens,output_tokens,reasoning_tokens,computed_total_tokens,status)''')
        for attempt, status in [(0,'error'),(0,'completed'),(1,'completed'),(1,'completed')]:
            db.execute("insert into model_usage values ('fixture-only',?,?, 'glm-5',90,70,10,5,100,?)",
                       (attempt,self.stamp,status))
        db.commit()
        with database(self.root / 'db/db.sqlite') as ro:
            with self.assertRaises(sqlite3.OperationalError):
                ro.execute('delete from model_usage')
        roots = dict(zcode=[self.root])
        service = MultiAgentUsage(roots=roots, data=self.root)
        service.reports.refresh()
        fresh = MultiAgentUsage(roots=roots, data=self.root)
        with patch('nx.agent_quota.Thread'):
            row = fresh.cached_report('all')['rows'][0]
        self.assertEqual([row[k] for k in ('tokens','input','cached','output','reasoning')], ['100','20','70','10','5'])
        self.assertEqual(row['daily'][0]['tokens'], '100')
        self.assertNotIn('fixture-only', service.reports.path.read_text())
        self.assertEqual(row['costs'][0]['pricing_status'], 'unpriced')

    def test_mixed_currency_and_retry(self):
        records = [dict(requestId='same', attempt=2, completedAt=self.stamp, model=dict(modelId='deepseek-v4-flash'),
                        response=dict(usage=dict(inputTokens=8, cacheReadTokens=3, outputTokens=7,
                                                 reasoningTokens=4, totalTokens=19))),
                   dict(requestId='same', attempt=1, completedAt=self.stamp, model=dict(modelId='glm-5'),
                        response=dict(usage=dict(inputTokens=300, outputTokens=1))),
                   dict(requestId='other', attempt=1, completedAt=self.stamp, model=dict(modelId='gpt-5.4'),
                        response=dict(usage=dict(inputTokens=10, outputTokens=2)))]
        self.write('rollout/model-io-sample.jsonl', *records)
        service = MultiAgentUsage(roots=dict(zcode=[self.root]), quota=Mock(**{'read.return_value':None}))
        row = service.report('all')['rows'][0]
        self.assertEqual(row['tokens'], '31')
        self.assertEqual(row['reasoning'], '4')
        self.assertEqual({cost['currency'] for cost in row['costs']}, {'CNY', 'USD'})

    def test_fallback(self):
        event = dict(completedAt=self.stamp, requestId='fixture', attempt=1, model={'modelId':'glm-5'},
                     request='hidden',response=dict(usage=dict(inputTokens=8,outputTokens=9,cacheReadTokens=4)))
        self.write('rollout/model-io-sample.jsonl', event,event)
        self.assertEqual([r.total for r in collect('zcode',[self.root])], [17])

    def test_opencode(self):
        db = self.db('opencode.db')
        db.execute('create table message(id,time_created,data)')
        for role in ('user','assistant','assistant'):
            data = dict(role=role,modelID='gpt-5.4',content='hidden',
                        tokens=dict(input=12,output=5,reasoning=4,cache=dict(read=10,write=3)))
            db.execute('insert into message values (1,?,?)',(self.stamp,json.dumps(data)))
        db.commit()
        self.assertEqual([r.total for r in collect('opencode',[self.root])], [34])

    def test_opencode_v2(self):
        db = self.db('opencode.db')
        db.execute('create table session_message(id,time_created,type,data)')
        data = dict(model=dict(id='gpt-5.4'),usage=dict(input=7,output=3))
        db.execute("insert into session_message values (1,?,'assistant',?)",(self.stamp,json.dumps(data)))
        db.commit()
        self.assertEqual([r.total for r in collect('opencode',[self.root])], [10])

    def test_copilot(self):
        event = dict(id='one',type='session.shutdown',timestamp=self.stamp,
                     data=dict(modelMetrics={'gpt-5.4':dict(usage=dict(inputTokens=7,cacheReadTokens=3,cacheWriteTokens=1,outputTokens=3))}))
        self.write('a/events.jsonl',event,event,{**event,'id':'two','type':'assistant.usage'})
        self.assertEqual([r.total for r in collect('copilot',[self.root])], [10])

    def test_gemini(self):
        event = dict(type='gemini',id='one',timestamp=self.stamp,model='gemini-3-pro',content='hidden',
                     tokens=dict(input=20,cached=15,output=8,thoughts=2,total=30))
        self.write('tmp/a/chats/session-a.json',dict(messages=[event]))
        self.write('tmp/b/chats/session-b.jsonl',event)
        self.write('antigravity/a/chats/session-c.jsonl',{**event,'id':'two'})
        rows = collect('gemini',[self.root / 'tmp'])
        self.assertEqual([r.total for r in rows],[30])
        self.assertNotIn('hidden',repr(rows))

    def test_absent(self):
        service = MultiAgentUsage(roots={agent:[self.root] for agent in ADAPTERS},
                                  quota=Mock(**{'read.return_value':None}))
        result = service.report()
        self.assertFalse(any(result['available'].values()))
        self.assertFalse(result['rows'])

    def test_quota(self):
        payload = dict(data=dict(limits=[
            dict(type='TOKENS_LIMIT',unit=3,number=5,percentage=40,nextResetTime=self.stamp),
            dict(type='TOKENS_LIMIT',unit=6,percentage=0),
            dict(type='TIME_LIMIT',unit=5,number=1,percentage=100),
            dict(type='TIME_LIMIT',unit=3,number=5,percentage=80)]))
        self.assertEqual([w['remaining_fraction'] for w in parse_limits(payload)], [.6,1,0])
        cache = self.write('cache.json',dict(entryStatus=dict(updatedAt=self.stamp)))
        service = ZcodeQuota(cache,path=self.root/'quota.json')
        with patch('nx.zcode_quota.binding',return_value=(None,None,None)):
            service.refresh()
            self.assertIsNone(service.result)
        with patch('nx.zcode_quota.binding',return_value=('api.z.ai','fixture-only','id')), \
             patch('nx.zcode_quota.query',return_value=payload) as query:
            service.refresh()
            previous = service.result
            self.assertNotIn('fixture-only',service.path.read_text())
            query.side_effect = TimeoutError
            with self.assertLogs('nx.agent_quota',level='WARNING'):
                service._update()
            self.assertEqual(service.result['quota']['groups'], previous['quota']['groups'])
            self.assertTrue(service.result['quota']['stale'])
        with patch('nx.zcode_quota.binding',return_value=(None,None,None)), patch('nx.agent_quota.Thread'):
            self.assertIsNone(service.read())
            self.write('cache.json', dict(quota=payload, updatedAt=self.stamp))
            service.refresh()
            self.assertEqual(len(service.read()['groups'][0]['buckets']), 3)
