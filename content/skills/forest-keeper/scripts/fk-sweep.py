#!/usr/bin/env python3
import argparse as AP,fcntl as fc,json as js,os,re,shutil,subprocess as sp,sys,time
from concurrent.futures import ThreadPoolExecutor as TPE
from datetime import datetime as DT,timezone as TZ
from pathlib import Path as P
G,D,S,I,U,L=os.environ.get,lambda x:x if isinstance(x,dict)else{},str,isinstance,time.time,len
B,K0="/var/lib/agent-platform","park-kyungchan/"
WORK_DIR,RD=P(G("FK_WORK_DIR","/root/workspace/work/ws-work-consolidation")),P(G("FK_REPO_DIR","/root/workspace/platforms/lifecycle-platform"))
FREEZE_PATH,ADHOC_DIR,LEDGER_DIR=P(G("FK_FREEZE_PATH","/var/lib/ontology-platform/ont/v2/schema-freeze.json")),P(G("FK_ADHOC_DIR",f"{B}/runs/adhoc")),P(G("FK_LEDGER_DIR",f"{B}/api"))
BL,AL0=P(f"{B}/build.lock"),P(f"{B}/archive/lock")
LR,AL,SRN=re.compile(r"\[lane:(execution_order|design_intake|side_artifact|preference|stop)\]"),re.compile(r"\[lane:([^\]]+)\]"),re.compile(r"[A-Za-z0-9._:/#-]{1,128}")
OFA,FBS,QP,UR,AU,DD="open_findings_by_age","findings_by_state","quota_pools","unrouted_readings","active_units","deliver_drift"
PO,CO,DL,QW="planned_dag_overlaps","concurrent_write_set_overlaps","deliver_drift_or_lag","quota_window_alert"
IM,EM,PR,DR,DC,OU="installed_matches_main","effective_modes","paused_rules","disabled_rules","disabled_rules_count","owing_use"
RM,RF,PV,UT,NK,OM="remaining_pct","reserve_floor_pct","provider","updated_at","native_key","origin_main"
A0,P0,D0,S0,H,M="active","paused","disabled","state","high","medium"
RN={f"{K0}agent-platform":f"{K0}lifecycle-platform",f"{K0}education-platform":f"{K0}academy-platform"}
RK,F,Q,J={A0:0,"muted":1,P0:2,D0:3},"FROM work.object_","SELECT ","json_build_object"
A,E,K,X,O,Z,C,JB,FS,JA,K1,FD="json_agg","'{}'::json","'[]'::json","count(*)","WHERE state='open'","ORDER BY _key","coalesce","::jsonb","now()-first_seen_at::timestamptz<'","json_object_agg(","'key',_key,",f"{F}finding"
ca=lambda x,d=K:f"{C}((SELECT {x}),{d})"
fc_=lambda d:f"{A}({J}({K1}'summary',left(summary,120)){Z}) {FD} {O} AND detector='watch:{d}"
ST=("draft","ready","running","accepted")
PE,BS,RE,SU,OE,U8,KY,MD,ER="parse_error","bad_shape","reason","services_unhealthy","os_error","utf-8","key","mode","read_error"
PG_SQL=f"{Q}{J}('agent_sessions',({Q}{X} {F}agent_session),'automation_rules',({Q}{X} {F}automation_rule),'open_act_findings',({Q}{X} {FD} {O} AND severity='act'),'{FBS}',{ca(f'{JA}state,c)FROM({Q}state,{X} c {FD} GROUP BY 1)s',E)},'{OFA}',{ca(f'''{JA}b,c)FROM({Q}CASE WHEN {FS}24 hours'THEN'lt_24h'WHEN {FS}7 days'THEN'd1_to_d7'WHEN {FS}14 days'THEN'd7_to_d14'ELSE'gt_14d'END b,{X} c {FD} {O} GROUP BY 1)a''',E)},'{UR}',{ca(f"{A}(left({C}(reading,''),80)){F}request WHERE status='current'AND route IS NULL")},'{QP}',{ca(f"{A}({J}({K1}'{PV}',{PV},'{RM}',{RM},'{RF}',{RF},'{UT}',{UT}){Z}){F}credit_pool WHERE _key LIKE'quota-%'")},'main_red',{ca(fc_('checks')+"'AND summary LIKE'main red %'")},'{DD}',{ca(fc_('delivery')+"'")},'{AU}',{ca(f"{A}({J}({K1}'intent',{C}(intent{JB}->>'{NK}',''),'repository',{C}(repository,''),'state',state,'write_set',{C}(write_set{JB},'[]'{JB}),'depends_on',{C}(depends_on{JB},'[]'{JB})){Z}){F}unit WHERE state IN{ST}")});"
def run(a,timeout=8):
 try:c=sp.run(a,stdin=-3,capture_output=True,text=True,timeout=timeout);return c.returncode,c.stdout.strip(),c.stderr.strip()
 except Exception as x:return-1,"",S(x)
_e=lambda p,c,d:dict(probe=p,code=c,detail=S(d)[:200])
def _j(t):
 try:return js.loads(t)
 except Exception:pass
def _ts(s):
 try:return DT.fromisoformat(s.replace("Z","+00:00")).timestamp()if I(s,S)and s else None
 except ValueError:pass
def _rj(p,a,t):
 rc,o,er=run(a,t);d=_j(o)if not rc and o[:1]=="{"else None
 return(None,_e(p,f"rc_{rc}",er or o or"nz"))if rc else((d,None)if I(d,dict)else(None,_e(p,PE,o[:120]or"")))
def check_lock_free(p):
 p=P(p)
 if not p.exists():return dict(exists=False,free=None)
 try:
  fd=os.open(S(p),0)
  try:fc.flock(fd,6);fc.flock(fd,8);return dict(exists=True,free=True)
  except BlockingIOError:return dict(exists=True,free=False)
  finally:os.close(fd)
 except OSError as x:return dict(exists=True,free=None,error=S(x))
nr=lambda r:RN.get((r or"").strip(),(r or"").strip())
ph=lambda a,b:a==b or(a[-3:]=="/**"and b[:L(a)-2]==a[:-2])or(b[-3:]=="/**"and a[:L(b)-2]==b[:-2])
dk=lambda u:{x if I(x,S)else x[NK]for x in u.get("depends_on")or[]if(I(x,S)and x)or(I(x,dict)and I(x.get(NK),S)and x[NK])}
def td(m,k):
 s,q=set(),list(m.get(k,()))
 while q:
  c=q.pop()
  if c not in s:s.add(c);q+=m.get(c,())
 return s
def l_sd():
 o={}
 try:rs=D(D(_j(P(G("AP_POLICY_FILE","/etc/agent-platform/policy.json")).read_text(U8))).get("repositories"))
 except OSError:return o
 for k,v in rs.items():
  d=D(v).get("shared_docs")
  if I(d,list):o.setdefault(nr(k),set()).update(x for x in d if I(x,S))
 return o
def eo_(us,sd=None):
 if us is None:return[],[],None
 if not I(us,list):return[],[],_e("ov",BS,"list")
 ac=[u for u in us if I(u,dict)and u.get(S0)in ST and I(u.get(KY),S)]
 m={u[KY]:dk(u)for u in ac};an={k:td(m,k)for k in m};pl,co=[],[]
 ws=sorted([(u,nr(u.get("repository")),[p for p in u.get("write_set")or[]if I(p,S)and p])for u in ac if u.get("write_set")],key=lambda x:x[0][KY])
 for i,(a,ra,wa)in enumerate(ws):
  ka,s=a[KY],(sd or{}).get(ra,())
  for b,rb,wb in ws[i+1:]:
   hs=sorted({x for x in wa for y in wb if ph(x,y)and x not in s and y not in s})if ra==rb else[]
   if hs:
    kb=b[KY];ab,ba=ka in an[kb],kb in an[ka];sr=ab^ba;d_,u_=(b,a)if ab else(a,b)
    ok=sr and(d_[S0]not in ST[1:3]or u_[S0]=="merged")
    (pl if ok else co).append(dict(zip(("unit","other_unit","intent","other_intent","repository",S0,"other_state","pattern","patterns",RE),(ka,kb,a.get("intent",""),b.get("intent",""),ra,a[S0],b[S0],hs[0],hs,"depends_on"if ok else("dep_active_before_upstream_merged"if sr else("cycle"if ab else"unserialized"))))))
 return pl,co,None
def p_h():
 if G("HERDR_ENV")!="1":return[],None
 d,e=_rj("herdr",["herdr","agent","list"],4);a=D(D(d).get("result")).get("agents")
 return([],e)if e else(([dict(zip(("name","pane_id","tab_id","status","cwd"),(x.get(k)for k in("name","pane_id","tab_id","agent_status","cwd"))))for x in a if I(x,dict)],None)if I(a,list)else([],_e("herdr",BS,"list")))
_on=lambda x:I(x,S)and bool(SRN.fullmatch(x))
def _em(n,r,em,rm,pr,hm):
 for s in(em,hm):
  if s.get(n)in RK:return s[n]
 m,v=rm.get(n),pr.get(n);m=m if m in RK else None;p=(v.get(MD)if v.get(MD)in RK else P0)if I(v,dict)else None
 return((A0 if r["enabled"]else D0)if m in(None,A0)else m)if p is None else(p if m is None or RK[p]>RK[m]else m)
def p_orch():
 d,e=_rj("orch",["ap","orchestrate","status"],8)
 if e:return{},e
 g,be=d.get,lambda m:({},_e("orch","bad_rules_schema",m));rs,rc=g("rules"),g("rules_count")
 if not I(rs,list)or type(rc)is not int or rc!=L(rs):return be("rules")
 em,rm,pr,rh=D(g(EM)),D(g("rule_modes")),D(g(PR)),g("rule_health")
 hm={x["rule"]:x.get(EM[:-1])for x in(rh if I(rh,list)else[])if I(x,dict)and I(x.get("rule"),S)}
 ds,eo,pa,st,nw=set(),{},[],[],U()
 for r in rs:
  nm=r.get("name")if I(r,dict)else None
  if not _on(nm)or type(r.get("enabled"))is not bool:return be("rule")
  md=_em(nm,r,em,rm,pr,hm);eo[nm]=md
  if md!=A0 or S(r.get(S0)or"").lower()in(D0,P0,"auto_paused")or r.get(P0)is True:ds.add(nm)
 if DR in d:
  t_=d[DR]
  if not I(t_,list)or not all(_on(x)for x in t_):return be(D0)
  ds.update(t_)
 if DC in d and(type(d[DC])is not int or d[DC]!=L(ds)):return be("count")
 for rn,rv in sorted(pr.items()):
  if not _on(rn)or not I(rv,dict):return be(PR)
  if rv.get("manual")is False:
   pat=rv.get("paused_at");t=_ts(pat);ag=None if t is None else int(nw-t);it=dict(rule=rn,mode=rv.get(MD),paused_at=pat,age_s=ag)|{RE:rv.get(RE)};pa.append(it)
   if ag is None or ag>900:st.append(it)
 dl,ou,PA=sorted(ds),g(OU)if I(g(OU),dict)else None,"paused_auto"
 return{DC:L(dl),DR:dl,EM:eo,OU:ou,"rules_count":rc,"sessions_count":g("sessions_count",0),"inbox_depth":g("inbox_depth",0),"mode_conflicts":D(g("mode_conflicts")),PA:pa,f"{PA}_over_15m":st},None
def ev_q(pg,pe):
 if pe:return[],[],_e("quota","pg_failed",pe["code"])
 ps=pg.get(QP)
 if not I(ps,list)or not ps:m=[dict(status="missing")|{RE:"no_quota_credit_pools"}];return m,m,_e("quota","empty","empty")
 is_,wa,nw=[],[],U()
 for r in ps:
  if not I(r,dict):is_.append({RE:"bad_row"});continue
  p,fl,t=r.get(RM),r.get(RF),_ts(r.get(UT));bp=not I(p,(int,float))or I(p,bool)or not 0<=p<=100;b={KY:r.get(KY),PV:r.get(PV),RM:p}
  if bp or t is None or nw-t>10800:is_.append(b|{RE:"unavailable_pct"if bp else"stale_pool"})
  elif I(fl,(int,float))and not I(fl,bool)and p<=fl:wa.append(b|{RF:fl,RE:"below_reserve_floor"})
 return is_,wa+is_,(_e("quota","pool_unavailable",f"{L(is_)} bad")if is_ else None)
p_fn=lambda n:(lambda d,e:(None,e)if e else((L(d["answer"]),None)if I(d.get("answer"),list)else(None,_e(f"ont_fn:{n}",BS,"list"))))(*_rj(f"ont_fn:{n}",["ont","fn",n],5))
def p_g():
 r1,av,e1=run(["ap","--version"],4);r2,gt,e2=run(["git","-C",S(RD),"rev-parse","--short","origin/main"],4)
 es=[_e(f"parity:{k}",f"rc_{rc}",er or"")for k,rc,o,er in(("ap",r1,av,e1),("git",r2,gt,e2))if rc or not o];s=av.split()[-1][:8]if not r1 and av else""
 return{"ap_sha":s,OM:gt if not r2 else"",IM:None if es else s.startswith(gt[:7])},es
def p_a():
 nw,sl,es,st,rd=U(),[],{},[],lambda p:p.read_text(U8,"replace").splitlines()
 for p in(ADHOC_DIR.glob("*.jsonl")if ADHOC_DIR.is_dir()else()):
  try:
   ag=int(nw-p.stat().st_mtime)
   if 180<ag<1800 and not any((_j(l)or{}).get("event")=="result"for l in rd(p)[-5:]):sl.append(dict(log=p.name,silent_s=ag))
  except OSError as x:st.append(_e("adhoc",ER,f"{p.name}:{x}"))
 for n in("vertex","claude"):
  n+="-ledger.jsonl";lp=LEDGER_DIR/n
  if lp.is_file():
   rs=set()
   try:
    ls=[l for l in rd(lp)if l.strip()]
    for i,l in enumerate(ls):
     try:
      o=js.loads(l)
      if o.get("event")in("settle","settled")and o.get("rid"):rs.add(o["rid"])
     except ValueError as x:
      if i<L(ls)-1:st.append(_e(f"ledger:{n}",PE,x))
   except OSError as x:st.append(_e(f"ledger:{n}",ER,x))
   es[n]=L(rs)
 return dict(silent_adhoc_logs=sl,settled_batch_keys=es),st
def lo(rs):
 iv,u=[],0
 for r in rs or[]:
  m=AL.search(r or"")
  if not m:u+=1
  elif not LR.search(r or""):iv.append(m.group(0))
 return dict(unclassified=u,invalid_tags=iv)
def main(argv=None):
 a=AP.ArgumentParser();a.add_argument("--strict",action="store_true");args=a.parse_args(argv);t0,es=time.monotonic(),[]
 wo,rj,fp="write_set_overlaps",lambda p,c,t:(p,lambda:(lambda d,e:(d or{},e))(*_rj(p,c,t)),({},None)),lambda n:(f"ont_fn:{n}",lambda:p_fn(n),(None,None))
 ts=[("herdr",p_h,([],None)),rj("brief",["ap","status","--sql-brief"],10),("orch",p_orch,({},None)),rj("pg17",["docker","exec","--user","postgres","ap-pg","psql","-U","postgres","-d","corpus","-Atc",PG_SQL],6),("parity",p_g,({"ap_sha":"",OM:"",IM:None},[])),fp("sql_units_owing_use"),fp("sql_write_set_overlap")]
 def gr(n,f,df):
  try:return f.result()
  except Exception as x:es.append(_e(n,"exception",x));return df
 with TPE(8)as ex:(ag,e),(br,e2),(oc,e3),(pg,pe),(pa,pl),(ow,e5),(ov,e6)=[gr(n,f,df)for(n,_,df),f in zip(ts,[ex.submit(fn)for _,fn,_ in ts])]
 qi,qa,qe=ev_q(pg,pe);po,co,oe=eo_(None if pe else pg.get(AU),l_sd());ad,ae=p_a();es+=[x for x in(e,e2,e3,pe,e5,e6,qe,oe)if x]+pl+ae;fr={}
 if FREEZE_PATH.exists():
  try:fr=D(js.loads(FREEZE_PATH.read_text(U8)))
  except Exception as x:es.append(_e("freeze",PE,x))
 try:du=shutil.disk_usage("/");dp,df=round(du.used/du.total*100,1),round(du.free/1024**3,1)
 except OSError as x:dp,df=-1.0,-1.0;es.append(_e("disk",OE,x))
 wd,lk=WORK_DIR/"wt",dict(build_lock=check_lock_free(BL),archive_lock=check_lock_free(AL0));wn=L(list(wd.iterdir()))if wd.is_dir()else 0
 es+=[_e(f"lock:{k}",OE,v["error"])for k,v in lk.items()if v.get("error")]
 dfd=pg.get(DD)if I(pg.get(DD),list)else[];bm=pa[IM]is False;dr=dict(drifted=bool(bm or dfd),installed_behind_main=bm,ap_sha=pa["ap_sha"],delivery_findings=dfd)|{OM:pa[OM]}
 ln,idl,sl=lo(pg.get(UR,[])),[x["name"]for x in ag if x["status"]=="idle"and x["cwd"]==S(WORK_DIR)],ad["silent_adhoc_logs"]
 mk=lambda s,k,d:dict(severity=s,code=k,detail=d)
 al=[mk(s,k,d)for s,xs in((H,((es,"probe_failed",es),(idl and pg.get("open_act_findings"),"idle_lead_with_open_act_work",idl),(pg.get("agent_sessions")==0 and ag and not pe,"session_liveness_untracked_in_store",L(ag)),(sl,"silent_headless_run_log",sl),(br.get(SU),SU,br.get("services")),(lk["build_lock"]["free"]is False,"build_lock_contended",S(BL)),(co,CO,co),(oc.get(DC),"orchestrate_rules_disabled",oc.get(DR,[])),(pg.get("main_red"),"main_ci_red",pg.get("main_red")))),(M,((dp>=80,"root_disk_above_80pct",f"{dp}% ({df} GiB free, wt={wn})"),(qi,"quota_probe_unavailable",qi),(qa,QW,qa),(ln["invalid_tags"],"invalid_lane_tag",ln["invalid_tags"]),(bm,"installed_behind_main",pa),(dr["drifted"],DL,dr))))for c,k,d in xs if c]+[mk(H,"rule_paused_auto_over_15m",x)for x in oc.get("paused_auto_over_15m")or[]]
 ws,ou=br.get(wo),oc.get(OU)
 print(js.dumps(dict(observed_at=DT.now(TZ.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),elapsed_ms=int((time.monotonic()-t0)*1000),parity=pa,schema_freeze_until=fr.get("soak_until"),disk_root=dict(used_pct=dp,free_gib=df,wt_dirs=wn),locks=lk,orch=oc,pg17={k:v for k,v in pg.items()if k not in(UR,FBS,OFA,QP,AU,DD)},backlog={wo:ov,PO:L(po),CO:L(co),FBS:pg.get(FBS,{}),OFA:pg.get(OFA,{}),"units_owing_use":ow,"owing_use_summary":ou,**{k:D(ou).get(k)for k in("actionable_owing_use","manual_legacy_grandfathered","manual_post_cutoff_owing")}},brief={k:br.get(k)for k in("active_holds","open_findings",SU)}|{wo:L(ws)if I(ws,list)else 0},herdr_agents=ag,adhoc=ad,lanes=ln,quota_issues=qi,probe_errors=es,alerts=al)|{DL:dr,PO:po,CO:co,QW:qa,QP:pg.get(QP,[])},ensure_ascii=False))
 return+(args.strict and bool(es))
if __name__=="__main__":sys.exit(main())
