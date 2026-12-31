"""The gate at the landing: lead-review refuses a Gemini-made change of more than 150 lines that no plan brought back. Written by Opus before it.

The fakes are those of test_lead_review.py; Git is real. The receipt is the one that plan back writes (plan.md of the skill lead)."""
import json, sys, unittest
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parent))
import test_lead_review as fakes  # noqa: E402
text = lambda n, word="line": "".join(f"{word} {i}\n" for i in range(n)).encode()


class Gate(unittest.TestCase):
    for _name in ("setUp", "tearDown", "_save", "_calls", "_run", "_rargs", "_repo"): locals()[_name] = getattr(fakes.LeadReviewTest, _name)  # not the tests themselves

    def change(self, *steps):
        """main holds old.py; each step is one commit of the pull request."""
        repo, self.git, put = self._repo(); self.git("update-ref", "refs/remotes/origin/main", put({b"old.py": text(300, "old")}))
        self.heads = [put(s) for s in steps]; self.git("update-ref", "refs/remotes/origin/b", self.heads[-1]); self.clone = repo
        self.cfg.update({"head": self.heads[-1], "adhoc_out": f"Verdict: accept\n{self.heads[-1]}\n\nok\n"}); self._save()
    def receipt(self, name="r", repository="o/r", **files):
        (self.root / "plans").mkdir(exist_ok=True); (self.root / f"plans/{name}.json").write_text(json.dumps({"digest": name, "repository": repository, "files": {k + ".py": v for k, v in files.items()}}))
    def look(self, want, *extra):
        g = self.task / "g.md"; g.write_text("Goal."); self.log.unlink(missing_ok=True)
        r = self._run(fakes.REVIEW, self._rargs(g, "--clone", str(self.clone), *extra), extra={"AP_PLANS_DIR": str(self.root / "plans")})
        began = any(c["argv"][:2] == ["review", "start"] for c in self._calls("ap"))
        self.assertEqual((r.returncode, r.stderr.startswith("plan_missing: "), began), (0, False, True) if want == "lands" else (2, True, False), r.stderr[-600:]); return r

    def test_151_lines_without_a_plan_do_not_land(self):
        self.change({b"new.py": text(151)}); self.assertIn("151", self.look("refused").stderr); self.look("refused", "--author-model", "gemini-4-neon-high"); self.look("lands", "--author-model", "opus")
        self.git("update-ref", "refs/remotes/origin/main", self.heads[0]); self.git("reset", "-q", "--hard", self.heads[0]); (self.clone / "new.py").write_bytes(text(150)[:-1]); (self.clone / "two.py").write_bytes(text(148)); self.git("add", "-A"); self.git("commit", "-qm", "c")
        head = self.git("rev-parse", "HEAD"); self.git("update-ref", "refs/remotes/origin/b", head); self.cfg.update({"head": head, "adhoc_out": f"Verdict: accept\n{head}\n\nok\n"}); self._save(); self.look("refused")
        (self.clone / "two.py").write_bytes(text(147)); self.git("commit", "-qam", "c"); head = self.git("rev-parse", "HEAD"); self.git("update-ref", "refs/remotes/origin/b", head); self.cfg.update({"head": head, "adhoc_out": f"Verdict: accept\n{head}\n\nok\n"}); self._save(); self.look("lands")
    def test_what_a_plan_brought_back_lands(self):
        self.change({b"new.py": text(400), b"test.py": text(200, "test")}); blob = lambda p: self.git("rev-parse", f"HEAD:{p}.py"); self.look("refused")
        self.receipt(repository="o/other", new=blob("new"), test=blob("test")); self.look("refused"); self.receipt(new=blob("new")); self.look("refused")
        self.receipt("second", repository="O/R", test=blob("test")); self.look("lands")
    def test_a_mend_counts_only_how_far_it_went(self):
        self.change({b"new.py": text(400)}, {b"new.py": text(400) + text(150, "mend")}); first = self.git("rev-parse", "HEAD~1:new.py"); self.look("refused"); self.receipt(new=first); self.look("lands")
        self.receipt(new="1" * 40); self.look("refused"); (self.root / "plans/broken.json").write_text("{"); self.receipt(old=first, new=None); self.look("refused")
    def test_a_second_look_counts_the_whole_change(self):
        self.change({b"new.py": text(100)}, {b"new.py": text(100), b"more.py": text(100)}); rep = self.task / "old.md"; rep.write_text(f"Verdict: repair\n{self.heads[0]}\n\nMore.\n")
        self.cfg["reviews"] = [{"key": "rev0", "head": self.heads[0], "verdict": "repair", "report": str(rep), "closed_at": "2026-12-22T10:00:00Z"}]; self._save(); self.look("refused", "--since", self.heads[0])
    def test_a_planned_deletion_lands(self):
        repo, self.git, put = self._repo(); self.git("update-ref", "refs/remotes/origin/main", put({b"old.py": text(300)})); (repo / "old.py").unlink(); head = put({b"x.py": b"x\n"}); self.git("update-ref", "refs/remotes/origin/b", head)
        self.clone = repo; self.cfg.update({"head": head, "adhoc_out": f"Verdict: accept\n{head}\n\nok\n"}); self._save(); self.look("refused"); self.receipt(old=None); self.look("lands")


if __name__ == "__main__":
    unittest.main()
