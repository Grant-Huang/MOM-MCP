"""MOM-MCP B v1.0 hourly evidence triage. No GitHub writes."""
import datetime as dt
import json
import os
import re
import subprocess
from pathlib import Path

ROOT = "repos/Grant-Huang/MOM-MCP/"
NOW = dt.datetime.now(dt.timezone.utc)
def read(endpoint, pages=False):
    args = ["gh", "api", ROOT + endpoint]
    if pages:
        args[-1] += ("&" if "?" in endpoint else "?") + "per_page=100"
        args += ["--paginate", "--jq", ".[]"]
    out = subprocess.check_output(args, text=True, timeout=120)
    return [json.loads(row) for row in out.splitlines()] if pages else json.loads(out)

def age(time):
    return (NOW - dt.datetime.fromisoformat(time.replace("Z", "+00:00"))).total_seconds()/3600

def stamp(c):
    return c.get("submitted_at") or c.get("created_at") or ""

def scan():
    rows = read("issues?state=open", True)
    issues = {x["number"]:x for x in rows if "pull_request" not in x}
    control = issues[491]["body"].split("<!-- coordination-b:start -->")[-1].split("<!-- coordination-b:end -->")[0]
    findings = {}
    def flag(key, message, link):
        findings[key] = f"{message} [证据]({link})"
    since = (NOW-dt.timedelta(days=1)).strftime("%Y-%m-%dT%H:%M:%SZ")
    changed = read("issues?state=all&since="+since, True)
    closed = {i["number"] for i in changed if i["state"]=="closed" and not i.get("pull_request")}
    comments = {n:read(f"issues/{n}/comments",True) for n in issues.keys()|closed}
    for n,i in issues.items():
        if not re.search(fr"#{n}\b",control):
            flag(f"index:{n}",f"#{n} 核查总控归属与执行人",i["html_url"])
        if n not in (491,516,467,471,482):
            entries=[c for c in comments[n] if re.search(r"^## 交接[｜|]",c["body"]) and "已验收" not in c["body"].splitlines()[0]]
            if entries:
                c=entries[-1]
                if age(stamp(c))>=2 and not any(stamp(x)>stamp(c) and re.search("技术验收|规则 A|规划设计|已验收",x["body"]) for x in comments[n]):
                    flag(f"accept:{c['id']}",f"#{n} 交接满 2h，规划设计核查是否已验收",c["html_url"])
    prs = [x for x in rows if "pull_request" in x]+[x for x in changed if x.get("pull_request",{}).get("merged_at") and x["state"]=="closed"]
    for row in prs:
        n = row["number"]
        p = read(f"pulls/{n}")
        sha = p["head"]["sha"]
        events = read(f"pulls/{n}/reviews",True)+read(f"issues/{n}/comments",True)+read(f"pulls/{n}/comments",True)
        if p["merged_at"]:
            refs={int(x) for x in re.findall(r"#(\d+)\b",p["body"] or "")}
            hits=[c for k,cs in comments.items() for c in cs if k!=491 and
                  ("交接" in c["body"] and (f"#{n}" in c["body"] or p["merge_commit_sha"][:7] in c["body"]))]
            if age(p["merged_at"])>=1 and not hits and not refs.intersection(closed):
                flag(f"handoff:{n}",f"#{n} 合并满 1h，核查原评审首次交接",p["html_url"])
            continue
        if p["state"]!="open": continue
        commits=read(f"pulls/{n}/commits",True)
        checks=read(f"commits/{sha}/check-runs?per_page=100")["check_runs"]
        if not commits or commits[-1]["sha"]!=sha or read(f"pulls/{n}")["head"]["sha"]!=sha:
            raise RuntimeError("HEAD changed or commit history incomplete")
        decisions=[]
        for c in sorted(events,key=stamp):
            if c.get("state") in ("DISMISSED","PENDING") or not stamp(c): continue
            body=c.get("body") or ""
            if c.get("state")=="CHANGES_REQUESTED" or re.search(r"review-state: request-changes|【请求修改】|^请求修改|^阻塞项[：:]\s*(?!无)",body,re.M):
                decisions.append((c,"请求修改"))
            elif c.get("state")=="APPROVED" or "review-state: approved" in body:
                decisions.append((c,"评审通过待合并"))
        last=decisions[-1] if decisions else None
        if last and (last[0].get("commit_id")==sha or sha[:7] in last[0]["body"]):
            c,state=last
            if state=="请求修改":
                responded=any(stamp(x)>stamp(c) and re.search("接管|逐项回复|开始修改",x.get("body") or "") for x in events)
                if not responded:
                    for h,action in [(1,"核实开发接管"),(2,"规划设计协调")]:
                        if age(stamp(c))>=h: flag(f"change:{c['id']}:{h}",f"#{n} 请求修改满 {h}h，{action}",c["html_url"])
            else: flag(f"merge:{sha}",f"#{n} 核查评审通过后的合并责任",c["html_url"])
        elif age(max(p["created_at"],commits[-1]["commit"]["committer"]["date"]))>=1:
            flag(f"review:{sha}",f"#{n} 核对新提交时间、逐项回复与评审接管",p["html_url"])
        print(f"PR #{n} · {sha[:7]} · {len(events)} 条讨论及评审 · {len(checks)} 项检查")
    for end in re.findall(r"截至 (\d{4}-\d\d-\d\d \d\d:\d\d:\d\d) UTC",control):
        remaining=-age(end+"Z")
        if remaining<6:
            flag("window:"+end+str(remaining<=0),"窗口已到期，核查恢复" if remaining<=0 else "窗口不足 6h，核查授权版本、操作员和回退",issues[491]["html_url"])
    print(f"开放原单及汇总 {len(issues)} · 开放及近期合并 PR {len(prs)} · 待核线索 {len(findings)}")
    return findings

if __name__=="__main__":
    result=scan()
    path=Path("checkpoint.json")
    prior=json.loads(path.read_text()) if path.exists() else {}
    for key,value in result.items():
        if key not in prior.get("seen",[]): print("-",value)
    data={"utc":NOW.isoformat(),"active":result,"seen":sorted(set(prior.get("seen",[]))|result.keys())}
    path.with_suffix(".tmp").write_text(json.dumps(data,ensure_ascii=False))
    os.replace("checkpoint.tmp",path)
