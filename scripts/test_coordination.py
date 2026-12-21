"""Offline acceptance examples for #538. No real token or write is used."""
import datetime as dt
import os
import unittest
from unittest.mock import patch

import coordination as b

SHA = '4959bc9cc7df0b36962a0315c64634d4df6d969b'
PR = {'number': 538, 'head': {'sha': SHA, 'repo': {'full_name': b.REPO}}, 'draft': False,
      'created_at': '2026-12-20T22:20:44Z', 'state': 'open', 'merged_at': None,
      'author_association': 'OWNER', 'user': {'type': 'User'}}
ROW = ('#491 每小时协调 #538', '请求修改', '开发', SHA[:7], '评审', '修复', '提交', '2026-12-20T22:28:05Z')


def event(id_, title, time):
    return dict(id=id_, body=title, created_at=time, user={'type': 'User'},
                author_association='OWNER', html_url=f'{b.WEB}/pull/538#issuecomment-{id_}')


REVIEW = event(7895802362, f'## 评审结论｜请求修改｜PR #538｜{SHA}', ROW[-1])
REMINDER = event(7896699531, '## 协调｜请求修改满 1 小时 · 开发待接管\n请确认接管并逐项回复',
                 '2026-12-20T23:28:05Z')
ACK = event(7898492629, '## 开发 Agent｜确认接管｜#538｜4959bc9', '2026-12-21T01:18:56Z')


class Coordination(unittest.TestCase):
    def at(self, stamp):
        clock = patch.object(b, 'NOW', dt.datetime.fromisoformat(stamp.replace('Z', '+00:00')))
        clock.start()
        self.addCleanup(clock.stop)

    def setUp(self):
        self.at('2026-12-21T01:18:56Z')

    def notice(self, *events, pr=PR, row=ROW, entries=()):
        return b.pr_notice(pr, row, events, entries, pr['created_at'])

    def test_real_538_sequence(self):
        self.at('2026-12-20T23:28:04Z')
        self.assertIsNone(self.notice(REVIEW))
        self.at('2026-12-20T23:28:05Z')
        self.assertIn('1h', self.notice(REVIEW).level)
        self.at('2026-12-21T00:28:05Z')
        two = self.notice(REVIEW, REMINDER)
        self.assertIn('2h', two.level)
        self.assertEqual(two.owner, '开发')
        self.at(ACK['created_at'])
        self.assertIsNone(self.notice(REVIEW, REMINDER, ACK))
        self.assertEqual(two.key, self.notice(REVIEW, REMINDER, dict(ACK, user={'type': 'Bot'})).key)
        self.assertEqual(two.key, self.notice(REVIEW, dict(ACK, author_association='NONE')).key)
        self.assertTrue(b.developer(dict(ACK, body='## 修改回复｜方案 A 重做｜开发 Agent｜2026-12-20')))

    def test_longer_stale_ref_is_not_a_short_head(self):
        old = SHA[:7] + 'f' * 33
        for ref in (old, 'a' + SHA[:7], SHA + '0'):
            with self.subTest(ref=ref):
                self.assertIsNone(b.verdict(dict(REVIEW, body='请求修改 ' + ref), 538, SHA))
                self.assertFalse(b.developer_ack(dict(ACK, body='## 开发 Agent｜确认接管｜#538\n' + ref), 538, SHA))
        for ref in (SHA[:7], SHA):
            self.assertEqual(b.verdict(dict(REVIEW, body='请求修改 ' + ref), 538, SHA), '请求修改')
            self.assertTrue(b.developer_ack(dict(ACK, body='## 开发 Agent｜确认接管｜#538\n' + ref), 538, SHA))

    def test_verdict_and_sha(self):
        self.assertEqual(b.verdict(dict(REVIEW, state='COMMENTED'), 538, SHA), '请求修改')
        self.assertIsNone(b.verdict(REVIEW, 539, SHA))
        self.assertIsNone(b.verdict(REVIEW, 538, 'f'*40))
        self.assertIsNone(b.verdict(dict(REVIEW, author_association='NONE'), 538, SHA))
        self.assertEqual(b.verdict(dict(REVIEW, body='阻塞项：必须修复', commit_id=SHA), 538, SHA), '请求修改')
        for verdict, role in [('评审通过待合并', '评审'), ('需要规划设计 Agent 裁定', '规划设计')]:
            c = dict(REVIEW, body=f'## 评审结论|{verdict}|PR #538|{SHA[:7]}')
            self.assertEqual(self.notice(c, row=(ROW[0], '待复审', '评审', *ROW[3:])).owner, role)

    def test_changed_head_and_authorization(self):
        newer = dict(PR, head={'sha': 'b'*40})
        replied = dict(ACK, body='## 修改回复｜开发 Agent\n逐项回复 bbbbbbb')
        self.assertEqual(self.notice(REVIEW, replied, pr=newer).owner, '评审')
        self.assertEqual(self.notice(REVIEW, pr=newer).owner, '规划设计')
        self.assertIsNone(self.notice(REVIEW, row=(ROW[0], '待部署授权', '规划设计', *ROW[3:])))

    def test_handoff(self):
        merged = dict(PR, merged_at=ROW[-1], merge_commit_sha='e'*40, state='closed')
        self.assertEqual(self.notice(pr=merged).owner, '评审')
        record = dict(ACK, body='## 交接｜#491｜已合入待验收｜评审 Agent\n#538')
        row = (ROW[0], '待技术验收', '规划设计', *ROW[3:])
        self.assertIsNone(self.notice(pr=merged, row=row, entries=[record]))
        self.assertEqual(self.notice(pr=merged, entries=[record]).level, '交接已到')

    def test_cycle_duplicate_scope_and_release(self):
        def item(scope, task):
            return (scope, *ROW[1:5], task, *ROW[6:])
        x, y = item('#1 样本', '等待 #2'), item('#2 设计', '依赖 #1')
        self.assertEqual([a.level for a in b.audit_table([x, y], '')], ['循环等待'])
        self.assertFalse(list(b.audit_table([x, item('#1 窗口', '核实')], '')))
        self.assertTrue(list(b.audit_table([x, x], '')))

    def test_scope_conflict_is_one_event_even_with_pr(self):
        review = (ROW[0], '待复审', '评审', *ROW[3:])
        pair = [ROW, review]
        notices = list(b.audit_table(pair, ''))
        self.assertEqual(len(notices), 1)
        self.assertIn(ROW[0], notices[0].body())
        self.assertIn(ROW[-1], notices[0].body())
        self.assertEqual(notices, list(b.audit_table(pair[::-1], '')))
        with patch.object(b, 'read', side_effect=lambda path, *args: PR if path == 'pulls/538' else []):
            self.assertEqual(list(b.for_pr(538, pair)), [])
        second = [('#491 额外范围 #538', *r[1:]) for r in pair]
        self.assertEqual(len({x.key for x in b.audit_table(pair + second, '')}), 2)

    def test_developer_ack_must_reference_current_sha(self):
        stale = dict(ACK, body='## 开发 Agent｜确认接管｜#538｜aaaaaaa')
        self.assertIn('2h', self.notice(REVIEW, stale).level)
        other = dict(ACK, body='## 开发 Agent｜确认接管｜#539｜4959bc9')
        self.assertIn('2h', self.notice(REVIEW, other).level)
        self.assertIsNone(self.notice(REVIEW, ACK))

    def test_developer_handoff_does_not_mean_planning_ack(self):
        handoff = event(7895875428, '## 交接｜#478｜已合入待验收｜代码评审 Agent', '2026-12-20T22:33:01Z')
        developer = event(7898530856, '## 状态更新｜三项开发任务全部合并｜开发 Agent｜2026-12-20\n'
                          '当前状态**待技术验收**，唯一执行人：规划设计 Agent', '2026-12-21T01:21:16Z')
        self.at('2026-12-21T01:22:00Z')
        expected = b.issue_notice(478, [handoff])
        self.assertEqual(expected.owner, '规划设计')
        self.assertEqual(expected, b.issue_notice(478, [handoff, developer]))
        confirmed = dict(developer, body='## 规划设计 Agent｜确认接管｜#478')
        self.assertIsNone(b.issue_notice(478, [handoff, developer, confirmed]))

    def test_deployment_waiting_on_merged_pr(self):
        merged = dict(PR, merged_at=ROW[-1], merge_commit_sha='e'*40, state='closed')
        waiting = (ROW[0], '待部署复验', '部署', SHA[:7], '记录', '等待 #538 合并', *ROW[6:])
        missing = self.notice(pr=merged, row=waiting)
        self.assertEqual(missing.owner, '评审')
        self.assertIn('缺交接', missing.level)
        record = dict(ACK, body='## 交接｜#491｜已合入待验收｜评审 Agent\n#538')
        result = self.notice(pr=merged, row=waiting, entries=[record])
        self.assertEqual(result.owner, '规划设计')
        self.assertEqual(result.level, '部署依赖已合并')
        hold = (ROW[0], '待部署授权', '规划设计', *waiting[3:])
        self.assertIsNone(self.notice(pr=merged, row=hold, entries=[record]))

    def test_write_guard(self):
        with patch.dict(os.environ, {'GITHUB_REF': 'refs/heads/pr'}), self.assertRaises(RuntimeError):
            b.run(True)

    def test_retry_verify_and_deduplicate_across_fresh_runs(self):
        # The only retained state is GitHub's list of comments on each target.
        ledger = {478: [], 491: []}
        def read(path):
            if path.startswith('issues/comments/'):
                return next(c for cs in ledger.values() for c in cs if c['id'] == int(path.split('/')[-1]))
            return PR

        def post(n, body):
            c = dict(id=n*100+len(ledger[n]), issue_url=f'https://api.github.com/{b.ROOT}issues/{n}',
                     user={'login': b.BOT}, body=body)
            ledger[n].append(c)
            return c

        item = self.notice(REVIEW, row=('#478 净额 #538', *ROW[1:]))
        with patch.object(b, 'comments', side_effect=ledger.get), patch.object(b, 'read', side_effect=read), \
                patch.object(b, 'post', side_effect=post), patch.object(b, 'refresh') as check:
            check.return_value = False
            b.deliver(item)
            self.assertFalse(any(ledger.values()))
            check.return_value = True
            with patch.object(b, 'post', side_effect=lambda n, body: post(n, body) if n == 478 else 1/0), \
                    self.assertRaises(ZeroDivisionError):
                b.deliver(item)
            self.assertEqual([len(cs) for cs in ledger.values()], [1, 0])
            b.deliver(item)
            b.deliver(item)
            self.assertEqual([len(cs) for cs in ledger.values()], [1, 1])
            b.deliver(self.notice(REVIEW))
            self.assertEqual(len(ledger[491]), 2)

    def test_head_changes_while_collecting(self):
        def read(path, *args):
            if path == 'pulls/538':
                return next(heads)
            if path.endswith('/commits'):
                return [{'sha': SHA, 'commit': {'committer': {'date': PR['created_at']}}}]
            return [REVIEW] if path == 'issues/538/comments' else []
        with patch.object(b, 'read', side_effect=read):
            heads = iter([PR, dict(PR, head={'sha': 'f'*40})])
            self.assertFalse(list(b.for_pr(538, [ROW])))
            heads = iter([PR, PR])
            self.assertEqual(list(b.for_pr(538, [ROW])), [self.notice(REVIEW)])


if __name__ == '__main__':
    unittest.main()
