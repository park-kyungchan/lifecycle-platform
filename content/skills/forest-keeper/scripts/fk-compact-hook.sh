#!/bin/sh
# SessionStart[compact] hook (FK Session A). -c preserves stdin JSON.
exec python3 -I -c '
import os,re,selectors as S_,signal as G,subprocess as P,sys,time
from json import loads as J,dumps as D
E=os.environ.get;I=isinstance;L=len;T=type;SD=os.path.dirname(os.path.realpath(sys.argv[1]));ST="--strict"in sys.argv[2:]
ci=lambda k,d,a,b:max(a,min(b,int(v,10)))if re.fullmatch(r"\d+",v:=E(k,""))else d
bi=lambda v,a=0,b=999999:max(a,min(b,v))if T(v)is int else 0
oi=lambda v:v if T(v)is int else None
tk=lambda v,n=64:re.sub(r"[^A-Za-z0-9._:-]+","_",str(v or""))[:n]or"unknown"
def ho(rc):
 if E("HERDR_ENV")!="1"or not(p:=E("HERDR_PANE_ID","")):return 0
 try:
  c=P.run([E("HERDR_BIN","herdr"),"agent","list"],stdin=-3,capture_output=1,timeout=.5)
  a=not c.returncode and L(c.stdout)<=262144 and J(c.stdout.decode()).get("result",{}).get("agents")
  return I(a,list)and any(I(e,dict)and e.get("pane_id")==p and e.get("name")=="forest-keeper"and I(w:=e.get("cwd"),str)and w and os.path.realpath(w)==rc for e in a)
 except Exception:return 0
def gt():
 r=0 if sys.stdin.isatty()else sys.stdin.buffer.read(65537)
 if not r or L(r)>65536:return 0
 try:h=J(r.decode("utf-8"))
 except Exception:return 0
 if not I(h,dict)or h.get("agent_id")or E("AP_ADHOC_ROLE")or h.get("hook_event_name")!="SessionStart"or h.get("source")!="compact":return 0
 pm=h.get("permission_mode");cw=h.get("cwd")
 if(pm is not None and(not I(pm,str)or pm=="plan"))or not I(cw,str)or not os.path.isdir(cw):return 0
 rc=os.path.realpath(cw);ps=rc.split("/")
 return L(ps)>=5 and ps[:4]==["","root","workspace","work"]and re.match(r"^ws-[A-Za-z0-9._-]+$",ps[4])and(ho(rc)or(E("AP_FK_SESSION")=="1"and E("AP_FK_ROLE")=="forest-keeper"))
if not ST and not gt():sys.exit(0)
TO=ci("FK_COMPACT_TIMEOUT_S",8,1,8);CAP=ci("FK_COMPACT_MAX_BYTES",4096,512,4096)
p=P.Popen([sys.executable,"-I",E("FK_SWEEP_BIN",SD+"/fk-sweep.py")]+(["--strict"]if ST else[]),stdin=-3,stdout=-1,stderr=-1,start_new_session=1)
for f in(p.stdout,p.stderr):os.set_blocking(f.fileno(),0)
sl=S_.DefaultSelector();sl.register(p.stdout,1,"o");sl.register(p.stderr,1,"e")
bf=bytearray();ec=ov=0;st="ok";dl=time.monotonic()+TO
def kp(g):
 try:os.killpg(p.pid,g)
 except ProcessLookupError:pass
while sl.get_map()and not ov:
 if(rm:=dl-time.monotonic())<=0:st="timeout";kp(G.SIGTERM);break
 for k,_ in sl.select(min(rm,.2)):
  try:ch=os.read(k.fd,16384)
  except BlockingIOError:continue
  except OSError:sl.unregister(k.fileobj);continue
  if not ch:sl.unregister(k.fileobj);continue
  if k.data=="o":
   if L(bf)+L(ch)>1048576:ov=1;st="capture_overflow";kp(G.SIGTERM);sl.unregister(k.fileobj)
   else:bf.extend(ch)
  elif(ec:=ec+L(ch))>4194304:ov=1;st="capture_overflow";kp(G.SIGTERM);sl.unregister(k.fileobj)
sl.close()
if st in("timeout","capture_overflow"):
 try:p.wait(2)
 except P.TimeoutExpired:
  kp(G.SIGKILL);p.wait(2)
  if st=="timeout":st="killed"
 rc=137 if st=="killed"else 124 if st=="timeout"else(p.returncode or 1)
else:rc=p.wait(2)
def bc(x):raise ValueError(x)
dt=None
if st=="ok":
 try:
  d=J(bf.decode(),parse_constant=bc)
  if I(d,dict)and I(d.get("observed_at"),str)and d["observed_at"]and all(I(d.get(k),dict)for k in("parity","brief","orch"))and all(I(d.get(k),list)for k in("alerts","probe_errors")):dt=d
  else:st="invalid_json"
 except Exception:st="invalid_json"
g=lambda k,df:v if I(v:=(dt or{}).get(k,df),T(df))else df
br,bl,oc,pa,dk,lk=g("brief",{}),g("backlog",{}),g("orch",{}),g("parity",{}),g("disk_root",{}),g("locks",{})
ra,rp=g("alerts",[]),g("probe_errors",[]);rd=oc.get("disabled_rules")if I(oc.get("disabled_rules"),list)else[]
al=sorted([{"severity":tk(a.get("severity"),12),"code":tk(a.get("code"))}for a in ra if I(a,dict)],key=lambda x:{"high":0,"medium":1,"low":2}.get(x["severity"],3))
pe=[{"probe":tk(e.get("probe")),"code":tk(e.get("code"))}for e in rp if I(e,dict)]
dr=[tk(x)for x in rd if I(x,str)];pf=any(a["code"]=="probe_failed"for a in al)
if st=="ok"and(pe or pf or rc):st="degraded"
w=br.get("write_set_overlaps");ovl=oi(w)if T(w)is int else L(w)if I(w,list)else oi(bl.get("write_set_overlaps"))
ap,om=pa.get("ap_sha"),pa.get("origin_main");du=dk.get("used_pct")
o={"hook":"fk-compact-hook","hook_status":st,"sweep_rc":rc,"observed_at":tk(dt["observed_at"],32)if dt else None,"brief":{"active_holds":oi(br.get("active_holds")),"open_findings":oi(br.get("open_findings")),"owing_use":oi(bl.get("units_owing_use")),"overlaps":ovl},"orch":{"rules_count":oi(oc.get("rules_count")),"sessions_count":oi(oc.get("sessions_count")),"inbox_depth":oi(oc.get("inbox_depth")),"disabled_rules_count":L(dr),"disabled_rules":dr},"alerts":al,"probe_errors":pe,"parity":{"installed_matches_main":pa.get("installed_matches_main")if I(pa.get("installed_matches_main"),bool)else None,"ap_sha":tk(ap,16)if ap else"","origin_main":tk(om,16)if om else""},"disk_root_pct":du if I(du,(int,float))and not I(du,bool)else None,"locks_count":L(lk),"omitted_alerts_count":0,"omitted_probe_errors_count":0,"omitted_disabled_rules_count":0,"truncated":False,"critical_overflow":False}
en=lambda x:(D(x,ensure_ascii=False,separators=(",",":"))+"\n").encode();b=en(o)
if L(b)>CAP:
 for k in("parity","disk_root_pct","locks_count","observed_at"):o.pop(k,None)
 o["truncated"]=True;b=en(o)
for f,c in((o["orch"]["disabled_rules"],"omitted_disabled_rules_count"),(o["probe_errors"],"omitted_probe_errors_count"),(o["alerts"],"omitted_alerts_count")):
 while L(b)>CAP and f:f.pop();o[c]+=1;b=en(o)
if L(b)>CAP:
 st="degraded"if st=="ok"else st
 o={"hook":"fk-compact-hook","hook_status":st,"sweep_rc":bi(rc,-999,999),"active_holds":bi(br.get("active_holds")),"alerts_count":bi(L(al)),"probe_errors_count":bi(L(pe)),"disabled_rules_count":bi(L(dr)),"critical_overflow":True,"truncated":True,"action":"run_fk_sweep_manually"};b=en(o)
sys.stdout.buffer.write(b);sys.stdout.buffer.flush()
sys.exit(1 if ST and(rc or st!="ok"or pe or pf or o.get("critical_overflow"))else 0)
' "$0" "$@"
