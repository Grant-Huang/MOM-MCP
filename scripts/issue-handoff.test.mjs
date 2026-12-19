import test from 'node:test';
import assert from 'node:assert/strict';
import {reconcile, report, template} from './issue-handoff.mjs';

const repo = 'Grant-Huang/AgentPod';
function valid(n) {
  return {id:n+500, user:{login:'dev'},author_association:'COLLABORATOR',
    body:template.replace('编号',n).replace('负责 Agent','dev').replace('日期','2026-12-20')
      .replaceAll('：','：已核对 #123 测试通过')};
}
function fixture(n=260,root=259) {
  const rows = new Map(), notes = new Map();
  const add = (number, state='closed') => {
    rows.set(number,{number,state,closed_at:'2026-12-20T12:00:00Z',state_reason:'completed'});
    notes.set(number,[]);
  };
  add(n); add(root,'open');
  const api = async (path,method,body) => {
    const [,key,sub] = path.split('?')[0].split('/');
    if (!key) return [...rows.values()];
    if (key==='comments') return Object.assign([...notes.values()].flat().find(c=>c.id===+sub),body);
    if (sub) {
      if (method==='POST') {
        const items=notes.get(+key);
        const saved={id:10000+items.length,user:{login:'github-actions[bot]'},...body};
        items.push(saved);
        return saved;
      }
      const offset=(Number(new URLSearchParams(path.split('?')[1]).get('page'))-1)*100;
      return notes.get(+key).slice(offset,offset+100);
    }
    return Object.assign(rows.get(+key),body);
  };
  return {rows,notes,add,api};
}
test('模板、错误编号、外部作者和后续阻塞不能过关',()=>{
  const c=valid(260);
  assert.equal(report([c],260),c);
  for(const bad of [{body:template},{author_association:'NONE'},
      {body:c.body.replace('已验收','阻塞')},{body:c.body.split('\n').slice(0,-1).join('\n')},
      {body:c.body.replaceAll('通过','未通过')}]) assert.equal(report([{...c,...bad}],260),null);
  assert.equal(report([c],261),null);
  assert.equal(report([c,{...c,body:c.body.replace('已验收','阻塞')}],260),null);
});
for(const [name,root,n] of [[repo,259,260],['Grant-Huang/MOM-MCP',491,483]]) {
  test(name+' 分页读取、自动回填、重复运行、链接删除修复和交接撤回',async()=>{
    const {rows,notes,api}=fixture(n,root);
    const run=()=>reconcile(name,{issue:{number:n}},api);
    notes.set(n,[...Array(100).fill(valid(999)),valid(n)]);
    await run(); await run();
    assert.equal(notes.get(root).length,1);
    assert.ok(notes.get(root)[0].body.includes('/issues/'+n+'#issuecomment-'+(n+500)));
    notes.set(root,[]); await reconcile(name,{},api);
    assert.equal(notes.get(root).length,1);
    notes.set(n,[]); await assert.rejects(run);
    assert.equal(rows.get(n).state,'open');
    assert.match(notes.get(root)[0].body,/失效/);
    assert.match(notes.get(n)[0].body,/重新打开/);
  });
}
test('总控必须等全部计划任务通过',async()=>{
  const {rows,notes,api,add}=fixture();
  const close=()=>{rows.get(259).state='closed';rows.get(259).state_reason='completed'};
  notes.get(259).push(valid(259));
  close(); await assert.rejects(reconcile(repo,{},api));
  assert.equal(rows.get(259).state,'open');
  for(let n=260;n<=271;n++){add(n);notes.get(n).push(valid(n))}
  close(); await reconcile(repo,{},api);
  assert.equal(rows.get(259).state,'closed');
});
test('总控写失败不能放行',async()=>{
  const {rows,notes,api}=fixture();
  notes.get(260).push(valid(260));
  await assert.rejects(reconcile(repo,{issue:{number:260}},async(p,m,b)=>{
    if(p==='issues/259/comments'&&m==='POST') throw Error('write denied');
    return api(p,m,b);
  }));
  assert.equal(rows.get(260).state,'open');
});
test('排除 PR、历史已结案和取消的任务',async()=>{
  const {api,rows,add}=fixture();
  rows.get(260).closed_at='2025-01-01T00:00:00Z';
  add(261);rows.get(261).state_reason='not_planned';
  add(262);rows.get(262).pull_request={};
  await reconcile(repo,{},api);
  for(const n of [260,261,262])assert.equal(rows.get(n).state,'closed');
});
test('重新打开子单会撤销原回填并重开总控',async()=>{
  const {api,rows,notes}=fixture();
  notes.get(260).push(valid(260));
  const issue={number:260};
  await reconcile(repo,{issue},api);
  rows.get(259).state='closed';
  rows.get(260).state='open';
  await reconcile(repo,{issue,action:'reopened'},api);
  assert.equal(rows.get(259).state,'open');
  assert.match(notes.get(259)[0].body,/失效/);
});
