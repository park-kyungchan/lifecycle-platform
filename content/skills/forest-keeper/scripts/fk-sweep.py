#!/usr/bin/env python3
"""Read-only FK sweep."""
import argparse as AP,fcntl as fc,json as js,os,re,shutil,subprocess as sp,sys,time
from concurrent.futures import ThreadPoolExecutor as TPE
from datetime import datetime as DT,timezone as TZ
from pathlib import Path as P
G,D,S,I,U,L=os.environ.get,lambda x:x if isinstance(x,dict)else{},str,isinstance,time.time,len
W,R,V,B=P(G("FK_WORK_DIR","/root/workspace/work/ws-work-consolidation")),P(G("FK_REPO_DIR","/root/workspace/platforms/lifecycle-platform")),"/var/lib/","/var/lib/agent-platform"
FREEZE_PATH,ADHOC_DIR,LEDGER_DIR=P(G("FK_FREEZE_PATH",f"{V}ontology-platform/ont/v2/schema-freeze.json")),P(G("FK_ADHOC_DIR",f"{B}/runs/adhoc")),P(G("FK_LEDGER_DIR",f"{B}/api"))
WORK_DIR,REPO_DIR,BUILD_LOCK_PATH,ARCHIVE_LOCK_PATH=W,R,P(f"{B}/build.lock"),P(f"{B}/archive/lock")
LR,AL,SRN=re.compile(r"\[lane:(execution_order|design_intake|side_artifact|preference|stop)\]"),re.compile(r"\[lane:([^\]]+)\]"),re.compile(r"[A-Za-z0-9._:/#-]{1,128}")
OFA,FBS,QP,UR="open_findings_by_age","findings_by_state","quota_pools","unrouted_readings"
RK,F,Q,J,C={"active":0,"muted":1,"paused":2,"disabled":3},"FROM work.object_","SELECT ","json_build_object","coalesce((SELECT "
A,E,K,X,O,Z="json_agg","'{}'::json","'[]'::json","count(*)","WHERE state='open'","ORDER BY _key"
PG_SQL=f"{Q}{J}('agent_sessions',({Q}{X} {F}agent_session),'automation_rules',({Q}{X} {F}automation_rule),'open_act_findings',({Q}{X} {F}finding {O} AND severity='act'),'findings_by_state',{C}json_object_agg(state,c) FROM ({Q}state,{X} c {F}finding GROUP BY 1)s),{E}),'open_findings_by_age',{C}json_object_agg(b,c) FROM ({Q}CASE WHEN now()-first_seen_at::timestamptz<'24 hours' THEN 'lt_24h' WHEN now()-first_seen_at::timestamptz<'7 days' THEN 'd1_to_d7' WHEN now()-first_seen_at::timestamptz<'14 days' THEN 'd7_to_d14' ELSE 'gt_14d' END b,{X} c {F}finding {O} GROUP BY 1)a),{E}),'unrouted_readings',{C}{A}(left(coalesce(reading,''),80)) {F}request WHERE status='current' AND route IS NULL),{K}),'quota_pools',{C}{A}({J}('key',_key,'provider',provider,'remaining_pct',remaining_pct,'reserve_floor_pct',reserve_floor_pct,'updated_at',updated_at) {Z}) {F}credit_pool WHERE _key LIKE 'quota-%'),{K}),'main_red',{C}{A}({J}('key',_key,'summary',left(summary,120)) {Z}) {F}finding {O} AND detector='watch:checks' AND summary LIKE 'main red %'),{K}));"
def run(a,timeout=8):
 try:c=sp.run(a,stdin=sp.DEVNULL,capture_output=True,text=True,timeout=timeout);return c.returncode,c.stdout.strip(),c.stderr.strip()
 except Exception as x:return-1,"",S(x)
def _e(p,c,d):return{"probe":p,"code":c,"detail":S(d)[:200]}
def _j(t):
 try:return js.loads(t)
 except Exception:return
def _ts(s):
 try:return DT.fromisoformat(s.replace("Z","+00:00")).timestamp()if I(s,S)and s else None
 except ValueError:return
def _rj(p,a,t):
 rc,o,er=run(a,t)
 if rc:return None,_e(p,f"rc_{rc}",er or o or"nz")
 d=_j(o)if o.startswith("{")else None
 return(d,None)if I(d,dict)else(None,_e(p,"parse_error",o[:120]or"empty"))
def check_lock_free(path):
 p=P(path)
 if not p.exists():return{"exists":False,"free":None}
 try:
  fd=os.open(S(p),os.O_RDONLY)
  try:fc.flock(fd,fc.LOCK_EX|fc.LOCK_NB);fc.flock(fd,fc.LOCK_UN);return{"exists":True,"free":True}
  except BlockingIOError:return{"exists":True,"free":False}
  finally:os.close(fd)
 except OSError as x:return{"exists":True,"free":None,"error":S(x)}
def p_herdr():
 if G("HERDR_ENV")!="1":return[],None
 d,e=_rj("herdr",["herdr","agent","list"],4)
 if e:return[],e
 a=D(d.get("result")).get("agents")
 return([{"name":x.get("name"),"pane_id":x.get("pane_id"),"tab_id":x.get("tab_id"),"status":x.get("agent_status"),"cwd":x.get("cwd")}for x in a if I(x,dict)],None)if I(a,list)else([],_e("herdr","bad_shape","agents not list"))
def p_brief():d,e=_rj("brief",["ap","status","--sql-brief"],10);return d or{},e
def _on(x):return I(x,S)and bool(SRN.fullmatch(x))
def _em(n,r,em,rm,pr,hm):
 for s in(em,hm):
  if s.get(n)in RK:return s[n]
 m,v=rm.get(n),pr.get(n);m=m if m in RK else None;p=(v.get("mode")if v.get("mode")in RK else"paused")if I(v,dict)else None
 return(("active"if r["enabled"]else"disabled")if m in(None,"active")else m)if p is None else(p if m is None or RK[p]>RK[m]else m)
def p_orch():
 d,e=_rj("orch",["ap","orchestrate","status"],8)
 if e:return{},e
 g,be,DR,DC=d.get,lambda m:({},_e("orch","bad_rules_schema",m)),"disabled_rules","disabled_rules_count"
 rs,rc=g("rules"),g("rules_count")
 if not I(rs,list)or type(rc)is not int or rc!=L(rs):return be("rules")
 em,rm,pr,mc,rh=D(g("effective_modes")),D(g("rule_modes")),D(g("paused_rules")),D(g("mode_conflicts")),g("rule_health")
 hm={x["rule"]:x.get("effective_mode")for x in(rh if I(rh,list)else[])if I(x,dict)and I(x.get("rule"),S)}
 ds,eo,pa,st,nw=set(),{},[],[],U()
 for r in rs:
  if not I(r,dict)or not _on(r.get("name"))or type(r.get("enabled"))is not bool:return be("rule")
  nm=r["name"];md=_em(nm,r,em,rm,pr,hm);eo[nm]=md
  if md!="active"or S(r.get("state")or"").lower()in("disabled","paused","auto_paused")or r.get("paused")is True:ds.add(nm)
 if DR in d:
  td=d[DR]
  if not I(td,list)or not all(_on(x)for x in td):return be("disabled")
  ds.update(td)
 if DC in d and(type(d[DC])is not int or d[DC]!=L(ds)):return be("count")
 for rn,rv in sorted(pr.items()):
  if not _on(rn)or not I(rv,dict):return be("paused_rules")
  if rv.get("manual")is False:
   t=_ts(rv.get("paused_at"));ag=int(nw-t)if t is not None else None;it={"rule":rn,"mode":rv.get("mode"),"paused_at":rv.get("paused_at"),"age_s":ag,"reason":rv.get("reason")};pa.append(it)
   if ag is None or ag>900:st.append(it)
 dl,ou=sorted(ds),g("owing_use")if I(g("owing_use"),dict)else None
 return{"rules_count":rc,"sessions_count":g("sessions_count",0),"inbox_depth":g("inbox_depth",0),DC:L(dl),DR:dl,"effective_modes":eo,"mode_conflicts":mc,"paused_auto":pa,"paused_auto_over_15m":st,"owing_use":ou},None
def probe_pg():d,e=_rj("pg17",["docker","exec","--user","postgres","ap-pg","psql","-U","postgres","-d","corpus","-Atc",PG_SQL],6);return d or{},e
def eval_q(pg,pe):
 if pe:return[],_e("quota","pg_failed",pe["code"])
 ps=pg.get(QP)
 if not I(ps,list)or not ps:return[{"status":"missing","reason":"no_quota_credit_pools"}],_e("quota","empty","no quota-* rows")
 iss,nw=[],U()
 for r in ps:
  if not I(r,dict):iss.append({"reason":"bad_row"});continue
  p,t=r.get("remaining_pct"),_ts(r.get("updated_at"));bp=not I(p,(int,float))or I(p,bool)or not 0<=p<=100
  if bp or t is None or nw-t>10800:iss.append({"key":r.get("key"),"provider":r.get("provider"),"remaining_pct":p,"reason":"unavailable_pct"if bp else"stale_pool"})
 return iss,(_e("quota","pool_unavailable",f"{L(iss)} bad")if iss else None)
def p_fn(n):
 d,e=_rj(f"ont_fn:{n}",["ont","fn",n],5)
 return(None,e)if e else((L(d["answer"]),None)if I(d.get("answer"),list)else(None,_e(f"ont_fn:{n}","bad_shape","not list")))
def p_git():
 es=[];r1,av,e1=run(["ap","--version"],4)
 if r1 or not av:es.append(_e("parity:ap",f"rc_{r1}",e1 or"empty"))
 r2,gt,e2=run(["git","-C",S(REPO_DIR),"rev-parse","--short","origin/main"],4)
 if r2 or not gt:es.append(_e("parity:git",f"rc_{r2}",e2 or"empty"))
 s=av.split()[-1][:8]if not r1 and av else""
 return{"ap_sha":s,"origin_main":gt if not r2 else"","installed_matches_main":None if es else s.startswith(gt[:7])},es
def p_adhoc():
 nw,sl,es,st=U(),[],{},[]
 if ADHOC_DIR.is_dir():
  for p in ADHOC_DIR.glob("*.jsonl"):
   try:
    ag=int(nw-p.stat().st_mtime)
    if 180<ag<1800 and not any((_j(l)or{}).get("event")=="result"for l in p.read_text("utf-8","replace").splitlines()[-5:]):sl.append({"log":p.name,"silent_s":ag})
   except OSError as x:st.append(_e("adhoc","read_error",f"{p.name}: {x}"))
 for n in("vertex-ledger.jsonl","claude-ledger.jsonl"):
  lp=LEDGER_DIR/n
  if not lp.is_file():continue
  rs=set()
  try:
   ls=[l for l in lp.read_text("utf-8","replace").splitlines()if l.strip()]
   for i,l in enumerate(ls):
    try:
     o=js.loads(l)
     if o.get("event")in("settle","settled")and o.get("rid"):rs.add(o["rid"])
    except ValueError as x:
     if i<L(ls)-1:st.append(_e(f"ledger:{n}","parse_error",x))
  except OSError as x:st.append(_e(f"ledger:{n}","read_error",x))
  es[n]=L(rs)
 return{"silent_adhoc_logs":sl,"settled_batch_keys":es},st
def lanes_of(rs):
 inv,u=[],0
 for r in rs or[]:
  m=AL.search(r or"")
  if not m:u+=1
  elif not LR.search(r or""):inv.append(m.group(0))
 return{"unclassified":u,"invalid_tags":inv}
def main(argv=None):
 a=AP.ArgumentParser();a.add_argument("--strict",action="store_true");args=a.parse_args(argv);t0,es=time.monotonic(),[]
 def gr(n,f,df):
  try:return f.result()
  except Exception as x:es.append(_e(n,"exception",x));return df
 with TPE(8)as ex:
  fs=[ex.submit(f,*x)for f,x in[(p_herdr,()),(p_brief,()),(p_orch,()),(probe_pg,()),(p_git,()),(p_fn,("sql_units_owing_use",)),(p_fn,("sql_write_set_overlap",))]]
  (ag,e),(br,e2),(oc,e3),(pg,pe),(pa,pl),(ow,e5),(ov,e6)=[gr(n,f,df)for n,f,df in zip(("herdr","brief","orch","pg17","parity","ont_fn:sql_units_owing_use","ont_fn:sql_write_set_overlap"),fs,[([],None),({},None),({},None),({},None),({"ap_sha":"","origin_main":"","installed_matches_main":None},[]),(None,None),(None,None)])]
 es.extend(x for x in(e,e2,e3,pe,e5,e6)if x);es.extend(pl)
 qi,qe=eval_q(pg,pe)
 if qe:es.append(qe)
 ad,ae=p_adhoc();es.extend(ae);fr={}
 if FREEZE_PATH.exists():
  try:fr=D(js.loads(FREEZE_PATH.read_text("utf-8")))
  except Exception as x:es.append(_e("freeze","parse_error",x))
 try:du=shutil.disk_usage("/");dp,df=round(du.used/du.total*100,1),round(du.free/1024**3,1)
 except OSError as x:dp,df=-1.0,-1.0;es.append(_e("disk","os_error",x))
 wd,lk=WORK_DIR/"wt",{"build_lock":check_lock_free(BUILD_LOCK_PATH),"archive_lock":check_lock_free(ARCHIVE_LOCK_PATH)}
 wn=L(list(wd.iterdir()))if wd.is_dir()else 0
 for k,v in lk.items():
  if v.get("error"):es.append(_e(f"lock:{k}","os_error",v["error"]))
 ln,idl,H,M=lanes_of(pg.get(UR,[])),[a["name"]for a in ag if a["status"]=="idle"and a["cwd"]==S(WORK_DIR)],"high","medium"
 al=[{"severity":s,"code":k,"detail":d}for c,s,k,d in[(es,H,"probe_failed",es),(idl and(pg.get("open_act_findings")or 0)>0,H,"idle_lead_with_open_act_work",idl),(pg.get("agent_sessions")==0 and ag and not pe,H,"session_liveness_untracked_in_store",L(ag)),(ad["silent_adhoc_logs"],H,"silent_headless_run_log",ad["silent_adhoc_logs"]),((br.get("services_unhealthy")or 0)>0,H,"services_unhealthy",br.get("services")),(dp>=80,M,"root_disk_above_80pct",f"{dp}% ({df} GiB free, wt={wn})"),(lk["build_lock"].get("free")is False,H,"build_lock_contended",S(BUILD_LOCK_PATH)),(qi,M,"quota_probe_unavailable",qi),(ln["invalid_tags"],M,"invalid_lane_tag",ln["invalid_tags"]),(pa["installed_matches_main"]is False,M,"installed_behind_main",pa),((oc.get("disabled_rules_count")or 0)>0,H,"orchestrate_rules_disabled",oc.get("disabled_rules",[])),(pg.get("main_red"),H,"main_ci_red",pg.get("main_red"))]if c]+[{"severity":H,"code":"rule_paused_auto_over_15m","detail":x}for x in oc.get("paused_auto_over_15m")or[]]
 wso,ou=br.get("write_set_overlaps"),oc.get("owing_use")
 print(js.dumps({"observed_at":DT.now(TZ.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),"elapsed_ms":int((time.monotonic()-t0)*1000),"parity":pa,"schema_freeze_until":fr.get("soak_until"),"disk_root":{"used_pct":dp,"free_gib":df,"wt_dirs":wn},"locks":lk,"orch":oc,"pg17":{k:v for k,v in pg.items()if k not in(UR,FBS,OFA,QP)},QP:pg.get(QP,[]),"backlog":{"units_owing_use":ow,"owing_use_summary":ou,**{k:ou.get(k)if ou else None for k in("actionable_owing_use","manual_legacy_grandfathered","manual_post_cutoff_owing")},"write_set_overlaps":ov,FBS:pg.get(FBS,{}),OFA:pg.get(OFA,{})},"brief":{k:br.get(k)for k in("active_holds","open_findings","services_unhealthy")}|{"write_set_overlaps":L(wso)if I(wso,list)else 0},"herdr_agents":ag,"adhoc":ad,"lanes":ln,"quota_issues":qi,"probe_errors":es,"alerts":al},indent=2,ensure_ascii=False))
 return 1 if args.strict and es else 0
if __name__=="__main__":sys.exit(main())
