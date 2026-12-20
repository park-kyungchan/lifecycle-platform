#!/usr/bin/env python3
"""Fail-closed Forest Keeper sweep (read-only, stdlib only)."""
import argparse,fcntl,json,os,re,shutil,subprocess,sys,time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime,timezone
from pathlib import Path
W=Path(os.environ.get("FK_WORK_DIR","/root/workspace/work/ws-work-consolidation"))
R=Path(os.environ.get("FK_REPO_DIR","/root/workspace/platforms/lifecycle-platform"))
FREEZE_PATH=Path(os.environ.get("FK_FREEZE_PATH","/var/lib/ontology-platform/ont/v2/schema-freeze.json"))
ADHOC_DIR=Path(os.environ.get("FK_ADHOC_DIR","/var/lib/agent-platform/runs/adhoc"))
LEDGER_DIR=Path(os.environ.get("FK_LEDGER_DIR","/var/lib/agent-platform/api"))
WORK_DIR,REPO_DIR=W,R
BUILD_LOCK_PATH,ARCHIVE_LOCK_PATH=Path("/var/lib/agent-platform/build.lock"),Path("/var/lib/agent-platform/archive/lock")
LR=re.compile(r"\[lane:(execution_order|design_intake|side_artifact|preference|stop)\]")
AL=re.compile(r"\[lane:([^\]]+)\]")
SRN=re.compile(r"[A-Za-z0-9._-]{1,64}")
PG_SQL=("SELECT json_build_object("
"'agent_sessions',(SELECT count(*) FROM work.object_agent_session),"
"'automation_rules',(SELECT count(*) FROM work.object_automation_rule),"
"'open_act_findings',(SELECT count(*) FROM work.object_finding WHERE state='open' AND severity='act'),"
"'findings_by_state',coalesce((SELECT json_object_agg(state,c) FROM (SELECT state,count(*) c FROM work.object_finding GROUP BY 1)s),'{}'::json),"
"'open_findings_by_age',coalesce((SELECT json_object_agg(b,c) FROM (SELECT CASE WHEN now()-first_seen_at::timestamptz<'24 hours' THEN 'lt_24h' WHEN now()-first_seen_at::timestamptz<'7 days' THEN 'd1_to_d7' WHEN now()-first_seen_at::timestamptz<'14 days' THEN 'd7_to_d14' ELSE 'gt_14d' END b,count(*) c FROM work.object_finding WHERE state='open' GROUP BY 1)a),'{}'::json),"
"'unrouted_readings',coalesce((SELECT json_agg(left(coalesce(reading,''),80)) FROM work.object_request WHERE status='current' AND route IS NULL),'[]'::json),"
"'quota_pools',coalesce((SELECT json_agg(json_build_object('key',_key,'provider',provider,'remaining_pct',remaining_pct,'reserve_floor_pct',reserve_floor_pct,'updated_at',updated_at) ORDER BY _key) FROM work.object_credit_pool WHERE _key LIKE 'quota-%'),'[]'::json));")
def run(argv,timeout=8):
 try:
  c=subprocess.run(argv,stdin=subprocess.DEVNULL,capture_output=True,text=True,timeout=timeout)
  return c.returncode,c.stdout.strip(),c.stderr.strip()
 except Exception as x:return -1,"",str(x)
def _e(p,c,d):return{"probe":p,"code":c,"detail":str(d)[:200]}
def _j(t):
 try:return json.loads(t)
 except Exception:return None
def _rj(p,argv,t):
 rc,o,er=run(argv,t)
 if rc!=0:return None,_e(p,f"rc_{rc}",er or o or "nonzero")
 d=_j(o) if o.startswith("{") else None
 return(d,None) if isinstance(d,dict) else(None,_e(p,"parse_error",o[:120] or "empty"))
def check_lock_free(path):
 p=Path(path)
 if not p.exists():return{"exists":False,"free":None}
 try:
  fd=os.open(str(p),os.O_RDONLY)
  try:
   fcntl.flock(fd,fcntl.LOCK_EX|fcntl.LOCK_NB);fcntl.flock(fd,fcntl.LOCK_UN)
   return{"exists":True,"free":True}
  except BlockingIOError:return{"exists":True,"free":False}
  finally:os.close(fd)
 except OSError as x:return{"exists":True,"free":None,"error":str(x)}
def p_herdr():
 if os.environ.get("HERDR_ENV")!="1":return[],None
 d,e=_rj("herdr",["herdr","agent","list"],4)
 if e:return[],e
 r=d.get("result");a=r.get("agents") if isinstance(r,dict) else None
 if not isinstance(a,list):return[],_e("herdr","bad_shape","agents not list")
 return[{"name":x.get("name"),"pane_id":x.get("pane_id"),"tab_id":x.get("tab_id"),"status":x.get("agent_status"),"cwd":x.get("cwd")} for x in a if isinstance(x,dict)],None
def p_brief():d,e=_rj("brief",["ap","status","--sql-brief"],10);return d or{},e
def p_orch():
 d,e=_rj("orch",["ap","orchestrate","status"],8)
 if e:return{},e
 rs,rc,be=d.get("rules"),d.get("rules_count"),lambda m:({},_e("orch","bad_rules_schema",m))
 if not isinstance(rs,list)or type(rc)is not int or rc!=len(rs):return be("rules")
 ds=set()
 for r in rs:
  if not isinstance(r,dict)or not isinstance(r.get("name"),str)or not SRN.fullmatch(r["name"])or type(r.get("enabled"))is not bool:return be("rule")
  if not r["enabled"]or str(r.get("state")or"").lower()in("disabled","paused","auto_paused")or r.get("paused")is True:ds.add(r["name"])
 if"disabled_rules"in d:
  td=d["disabled_rules"]
  if not isinstance(td,list)or any(not isinstance(x,str)or not SRN.fullmatch(x)for x in td):return be("disabled")
  ds.update(td)
 if"disabled_rules_count"in d and(type(d["disabled_rules_count"])is not int or d["disabled_rules_count"]!=len(ds)):return be("count")
 dl=sorted(ds)
 return{"rules_count":rc,"sessions_count":d.get("sessions_count",0),"inbox_depth":d.get("inbox_depth",0),"disabled_rules_count":len(dl),"disabled_rules":dl},None
def probe_pg():d,e=_rj("pg17",["docker","exec","--user","postgres","ap-pg","psql","-U","postgres","-d","corpus","-Atc",PG_SQL],6);return d or{},e
def eval_q(pg,pe):
 if pe:return[],_e("quota","pg_failed",pe["code"])
 ps=pg.get("quota_pools")
 if not isinstance(ps,list) or not ps:return[{"status":"missing","reason":"no_quota_credit_pools"}],_e("quota","empty","no quota-* rows")
 iss,now=[],time.time()
 for r in ps:
  if not isinstance(r,dict):iss.append({"reason":"bad_row"});continue
  pct,ts=r.get("remaining_pct"),r.get("updated_at")
  bp=not isinstance(pct,(int,float)) or isinstance(pct,bool) or pct<0 or pct>100
  st=True
  if isinstance(ts,str):
   try:st=(now-datetime.fromisoformat(ts.replace("Z","+00:00")).timestamp())>10800
   except ValueError:pass
  if bp or st:iss.append({"key":r.get("key"),"provider":r.get("provider"),"remaining_pct":pct,"reason":"unavailable_pct" if bp else "stale_pool"})
 return iss,(_e("quota","pool_unavailable",f"{len(iss)} bad") if iss else None)
def p_fn(n):
 d,e=_rj(f"ont_fn:{n}",["ont","fn",n],5)
 return(None,e) if e else((len(d["answer"]),None) if isinstance(d.get("answer"),list) else(None,_e(f"ont_fn:{n}","bad_shape","answer not list")))
def p_git():
 es=[];r1,av,e1=run(["ap","--version"],4)
 if r1!=0 or not av:es.append(_e("parity:ap",f"rc_{r1}",e1 or "empty"))
 r2,gt,e2=run(["git","-C",str(REPO_DIR),"rev-parse","--short","origin/main"],4)
 if r2!=0 or not gt:es.append(_e("parity:git",f"rc_{r2}",e2 or "empty"))
 s=av.split()[-1][:8] if r1==0 and av else ""
 return{"ap_sha":s,"origin_main":gt if r2==0 else "","installed_matches_main":None if es else bool(s.startswith(gt[:7]))},es
def p_adhoc():
 nw,sil,es,st=time.time(),[],{},[]
 sil_l=[]
 if ADHOC_DIR.is_dir():
  for p in ADHOC_DIR.glob("*.jsonl"):
   try:
    ag=int(nw-p.stat().st_mtime)
    if 180<ag<1800 and not any((_j(l) or{}).get("event")=="result" for l in p.read_text("utf-8","replace").splitlines()[-5:]):sil_l.append({"log":p.name,"silent_s":ag})
   except OSError as x:st.append(_e("adhoc","read_error",f"{p.name}: {x}"))
 for n in("vertex-ledger.jsonl","claude-ledger.jsonl"):
  lp=LEDGER_DIR/n
  if not lp.is_file():continue
  rs=set()
  try:
   ls=[l for l in lp.read_text("utf-8","replace").splitlines() if l.strip()]
   for i,l in enumerate(ls):
    try:
     o=json.loads(l)
     if o.get("event") in("settle","settled") and o.get("rid"):rs.add(o["rid"])
    except ValueError as x:
     if i<len(ls)-1:st.append(_e(f"ledger:{n}","parse_error",x))
  except OSError as x:st.append(_e(f"ledger:{n}","read_error",x))
  es[n]=len(rs)
 return{"silent_adhoc_logs":sil_l,"settled_batch_keys":es},st
def lanes_of(rs):
 inv,u=[],0
 for r in rs or[]:
  m=AL.search(r or "")
  if not m:u+=1
  elif not LR.search(r or ""):inv.append(m.group(0))
 return{"unclassified":u,"invalid_tags":inv}
def main(argv=None):
 ap=argparse.ArgumentParser(description="Fail-closed Forest Keeper sweep.")
 ap.add_argument("--strict",action="store_true");args=ap.parse_args(argv)
 t0,es=time.monotonic(),[]
 def gr(n,f,df):
  try:return f.result()
  except Exception as x:es.append(_e(n,"exception",x));return df
 with ThreadPoolExecutor(max_workers=8) as ex:
  fh,fb,fo,fg,fp=ex.submit(p_herdr),ex.submit(p_brief),ex.submit(p_orch),ex.submit(probe_pg),ex.submit(p_git)
  fow,fov=ex.submit(p_fn,"sql_units_owing_use"),ex.submit(p_fn,"sql_write_set_overlap")
  ag,e=gr("herdr",fh,([],None))
  if e:es.append(e)
  br,e=gr("brief",fb,({},None))
  if e:es.append(e)
  oc,e=gr("orch",fo,({},None))
  if e:es.append(e)
  pg,pe=gr("pg17",fg,({},None))
  if pe:es.append(pe)
  pa,pl=gr("parity",fp,({"ap_sha":"","origin_main":"","installed_matches_main":None},[]));es.extend(pl)
  ow,e=gr("ont_fn:sql_units_owing_use",fow,(None,None))
  if e:es.append(e)
  ov,e=gr("ont_fn:sql_write_set_overlap",fov,(None,None))
  if e:es.append(e)
 qi,qe=eval_q(pg,pe)
 if qe:es.append(qe)
 ad,ae=p_adhoc();es.extend(ae)
 fr={}
 if FREEZE_PATH.exists():
  try:p=json.loads(FREEZE_PATH.read_text("utf-8"));fr=p if isinstance(p,dict) else{}
  except Exception as x:es.append(_e("freeze","parse_error",x))
 try:du=shutil.disk_usage("/");dp,df=round(du.used/du.total*100,1),round(du.free/1024**3,1)
 except OSError as x:dp,df=-1.0,-1.0;es.append(_e("disk","os_error",x))
 wd=WORK_DIR/"wt";wn=len(list(wd.iterdir())) if wd.is_dir() else 0
 lk={"build_lock":check_lock_free(BUILD_LOCK_PATH),"archive_lock":check_lock_free(ARCHIVE_LOCK_PATH)}
 for k,v in lk.items():
  if v.get("error"):es.append(_e(f"lock:{k}","os_error",v["error"]))
 ln=lanes_of(pg.get("unrouted_readings",[]));al=[]
 if es:al.append({"severity":"high","code":"probe_failed","detail":es})
 idl=[a for a in ag if a["status"]=="idle" and a["cwd"]==str(WORK_DIR)]
 if idl and (pg.get("open_act_findings") or 0)>0:al.append({"severity":"high","code":"idle_lead_with_open_act_work","detail":[a["name"] for a in idl]})
 if pg.get("agent_sessions")==0 and ag and not pe:al.append({"severity":"high","code":"session_liveness_untracked_in_store","detail":len(ag)})
 if ad["silent_adhoc_logs"]:al.append({"severity":"high","code":"silent_headless_run_log","detail":ad["silent_adhoc_logs"]})
 if (br.get("services_unhealthy") or 0)>0:al.append({"severity":"high","code":"services_unhealthy","detail":br.get("services")})
 if dp>=80:al.append({"severity":"medium","code":"root_disk_above_80pct","detail":f"{dp}% ({df} GiB free, wt={wn})"})
 if lk["build_lock"].get("free") is False:al.append({"severity":"high","code":"build_lock_contended","detail":str(BUILD_LOCK_PATH)})
 if qi:al.append({"severity":"medium","code":"quota_probe_unavailable","detail":qi})
 if ln["invalid_tags"]:al.append({"severity":"medium","code":"invalid_lane_tag","detail":ln["invalid_tags"]})
 if pa["installed_matches_main"] is False:al.append({"severity":"medium","code":"installed_behind_main","detail":pa})
 if (oc.get("disabled_rules_count") or 0)>0:al.append({"severity":"high","code":"orchestrate_rules_disabled","detail":oc.get("disabled_rules",[])})
 wso=br.get("write_set_overlaps")
 print(json.dumps({"observed_at":datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),"elapsed_ms":int((time.monotonic()-t0)*1000),"parity":pa,"schema_freeze_until":fr.get("soak_until"),"disk_root":{"used_pct":dp,"free_gib":df,"wt_dirs":wn},"locks":lk,"orch":oc,"pg17":{k:v for k,v in pg.items() if k not in("unrouted_readings","findings_by_state","open_findings_by_age","quota_pools")},"quota_pools":pg.get("quota_pools",[]),"backlog":{"units_owing_use":ow,"write_set_overlaps":ov,"findings_by_state":pg.get("findings_by_state",{}),"open_findings_by_age":pg.get("open_findings_by_age",{})},"brief":{"active_holds":br.get("active_holds"),"open_findings":br.get("open_findings"),"services_unhealthy":br.get("services_unhealthy"),"write_set_overlaps":len(wso) if isinstance(wso,list) else 0},"herdr_agents":ag,"adhoc":ad,"lanes":ln,"quota_issues":qi,"probe_errors":es,"alerts":al},indent=2,ensure_ascii=False))
 return 1 if args.strict and es else 0
if __name__=="__main__":sys.exit(main())
