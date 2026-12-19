import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const start = '2026-12-19T18:18:44Z';
const range = (a, b) => Array.from({length:b-a+1}, (_, i) => a+i);
const plans = {
  'Grant-Huang/AgentPod': { control:259, tasks:range(260,271) },
  'Grant-Huang/MOM-MCP': { control:491, tasks:range(467,490) },
};
const bot = 'github-actions[bot]';
const trusted = c => ['OWNER','MEMBER','COLLABORATOR'].includes(c.author_association);
export const template = [
  '## 交接｜#编号｜已验收｜负责 Agent｜日期',
  '- 交付成果与使用入口：',
  '- 基线 → 提交 SHA / PR / 合并状态：',
  '- 改动文件、接口版本、配置与兼容影响：',
  '- 验收逐条：',
  '- 环境与数据：',
  '- 风险、未完成项、阻塞责任方与回退步骤：',
  '- 下一位 Agent：',
].join('\n');

export function report(comments, number) {
  const title = new RegExp('^## +交接[｜|]#'+number+'[｜|]');
  const latest = comments.filter(c => trusted(c) && title.test(c.body.trim())).at(-1);
  if (!latest) return null;
  const [heading, ...lines] = latest.body.trim().split(/\r?\n/);
  const [, , state, owner, date, extra] = heading.split(/[｜|]/).map(s => s.trim());
  if (extra !== undefined || state !== '已验收' || !owner || owner === '负责 Agent' ||
      !/^\d{4}-\d\d-\d\d$/.test(date ?? '')) return null;
  const fields = template.split('\n').slice(1).map(line => line.slice(2,-1));
  let index = -1;
  const parts = fields.map(() => []);
  for (const line of lines) {
    const match = /^- (.+?)[：:](.*)$/.exec(line);
    if (match && fields.includes(match[1])) {
      if (fields.indexOf(match[1]) !== ++index) return null;
      parts[index].push(match[2]);
    } else if (index >= 0) parts[index].push(line);
  }
  const values = parts.map(p => p.join(' ').trim());
  if (values.some(v => v.length < 2 || /^(?:待填|待补|TODO|TBD|N\/A|无|[-. …]+)$/i.test(v))) return null;
  if (!/\b[a-f0-9]{7,40}\b|#\d+|https:\/\//i.test(values[1])) return null;
  if (!/通过/.test(values[3]) || /未通过|待验收|未测|未执行|未跑|不通过/.test(values[3])) return null;
  return latest;
}

export async function reconcile(repo, event, api) {
  const { control, tasks } = plans[repo];
  const list = async path => {
    const all = [];
    for (let page = 1; ; page++) {
      const batch = await api(path+(path.includes('?')?'&':'?')+'per_page=100&page='+page);
      all.push(...batch);
      if (batch.length < 100) return all;
    }
  };
  const closed = x => !x.pull_request && x.state === 'closed' && x.state_reason !== 'not_planned';
  const issue = event.issue;
  async function invalidate(number) {
    ledger ??= await list('issues/'+control+'/comments');
    const marker = '<!-- handoff-v1:'+number+' -->';
    const existing = ledger.find(c => c.user.login === bot && c.body.startsWith(marker));
    const body = marker+'\n#'+number+' · 交接失效，请重新核对原单';
    if (existing && existing.body !== body) {
      await api('issues/comments/'+existing.id,'PATCH',{body});
      existing.body = body;
    }
  }
  if (issue?.pull_request) return;
  const failures = [];
  let ledger;
  async function ensure(number, comments) {
    const result = report(comments, number);
    if (!result) return '缺少符合模板的已验收交接评论';
    if (!Number.isSafeInteger(result.id)) throw Error('Invalid comment ID');
    const url = 'https://github.com/'+repo+'/issues/'+number+'#issuecomment-'+result.id;
    ledger ??= await list('issues/'+control+'/comments');
    const marker = '<!-- handoff-v1:'+number+' -->';
    const body = marker+'\n#'+number+' · 已验收交接 · [原单成果与下一步]('+url+')';
    const existing = ledger.find(c => c.user.login === bot && c.body.startsWith(marker));
    if (existing?.body !== body) {
      const saved = existing
        ? await api('issues/comments/'+existing.id, 'PATCH', {body})
        : await api('issues/'+control+'/comments', 'POST', {body});
      if (saved.body !== body || saved.user.login !== bot) throw Error('Backlink not confirmed');
      if (existing) existing.body = body;
      else ledger.push(saved);
    }
    return null;
  }
  async function check(number) {
    const current = await api('issues/'+number);
    if (!closed(current) || current.closed_at < start) return false;
    let reason, comments;
    try {
      comments = await list('issues/'+number+'/comments');
      reason = await ensure(number, comments);
    } catch (e) {
      console.error(number, e.message);
      reason = '交接记录读取或总控回填失败';
    }
    if (!reason) return true;
    // Recheck the closing instance before changing state.
    const now = await api('issues/'+number);
    if (!closed(now) || now.closed_at !== current.closed_at) return;
    await api('issues/'+number,'PATCH',{state:'open',state_reason:'reopened'});
    failures.push(number);
    await invalidate(number);
    const mark = '<!-- handoff-required -->';
    const message = mark+'\n**已重新打开** · '+reason+'。由仓库协作者按 #'+control+
      ' 填写下列各项，替换编号、负责人、日期，附提交或 PR 和通过证据，再关闭。\n\n~~~md\n'+template+'\n~~~';
    const notice = comments?.find(c => c.user.login === bot && c.body.startsWith(mark));
    if (!notice) await api('issues/'+number+'/comments','POST',{body:message});
    else if (notice.body !== message) await api('issues/comments/'+notice.id,'PATCH',{body:message});
  }
  if (issue && issue.number !== control) {
    try {
      if (event.action === 'reopened') {
        if ((await api('issues/'+issue.number)).state === 'open') await invalidate(issue.number);
      } else await check(issue.number);
    }
    catch (e) { failures.push(issue.number); console.error(e.message); }
    if ((failures.length || event.action === 'reopened') && tasks.includes(issue.number)) {
      const root = await api('issues/'+control);
      if (closed(root) && (await api('issues/'+issue.number)).state === 'open') {
        await api('issues/'+control,'PATCH',{state:'open',state_reason:'reopened'});
        await invalidate(control);
      }
    }
  } else {
    // Take the full snapshot before writes so pagination cannot skip an issue.
    const rows = await list('issues?state=all&since='+start+'&sort=created&direction=asc');
    const pending = new Set(tasks);
    for (const row of rows) {
      if (row.pull_request || row.number === control) continue;
      if (!closed(row)) { await invalidate(row.number); continue; }
      if (row.closed_at < start) continue;
      try {
        if (await check(row.number)) pending.delete(row.number);
      } catch (e) {
        failures.push(row.number);
        console.error(row.number,e.message);
      }
    }
    const root = await api('issues/'+control);
    if (closed(root) && pending.size) {
      await api('issues/'+control,'PATCH',{state:'open',state_reason:'reopened'});
      failures.push(control);
      await invalidate(control);
      await api('issues/'+control+'/comments','POST',{body:'总控仍有未验收任务：'+[...pending].map(n=>'#'+n).join(' ')});
    } else if (closed(root)) await check(control);
    else await invalidate(control);
  }
  if (failures.length) throw Error('Handoff unresolved: '+failures.join(', '));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const repo = process.env.GITHUB_REPOSITORY;
  const event = JSON.parse(readFileSync(process.env.GITHUB_EVENT_PATH,'utf8'));
  await reconcile(repo,event,async (path,method='GET',body) => {
    const response = await fetch('https://api.github.com/repos/'+repo+'/'+path,{
      method, redirect:'error', signal:AbortSignal.timeout(30000),
      headers:{Authorization:'Bearer '+process.env.GH_TOKEN, 'Content-Type':'application/json'},
      body:JSON.stringify(body)
    });
    if (!response.ok) throw Error(method+' '+path+' HTTP '+response.status);
    return response.json();
  });
}
