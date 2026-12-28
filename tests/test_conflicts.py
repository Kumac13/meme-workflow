"""既定のブランチに入った変更と、残りの作業のブランチとの衝突の知らせ。本物の git と、一時フォルダのリポジトリで確かめる。"""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from meme_workflow import conflicts, notice, store, wake, workers

ONE, TWO = "11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222"
CODEX = "33333333-3333-7333-8333-333333333333"


class Living:
    """watch.Sessions の代わり。live に居なければ終わっている。"""

    def __init__(self, live):
        self.live = live

    def ended(self, sid):
        return sid not in self.live


class Conflicts(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.patch(patch.dict(os.environ, dict(HOME=str(self.home), PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1",
                                               MEME_WORKFLOW_CLAUDE_HOME=str(self.home)), clear=True))
        self.live = {ONE, TWO}
        self.open, self.asked, run = {"a", "b", "c"}, 0, subprocess.run

        def without_gh(args, **options):
            """gh だけを代える。open は PR が開いているブランチ、None なら gh が失敗する。"""
            if args[0] != "gh":
                return run(args, **options)
            self.asked += 1
            prs = [dict(headRefName=name, isCrossRepository=False) for name in self.open or ()]
            prs.append(dict(headRefName="forked", isCrossRepository=True))
            return subprocess.CompletedProcess(args, self.open is None, json.dumps(prs), "")
        self.patch(patch.object(conflicts.subprocess, "run", without_gh))
        self.ensure = self.patch(patch.object(wake, "ensure"))
        self.patch(patch.object(conflicts, "FETCH_EVERY", 0))
        self.repo = self.home / "repo"
        self.repo.mkdir()
        self.git(self.home, "init", "-q", "--bare", "-b", "main", "origin")
        self.git(self.repo, "init", "-q", "-b", "main")
        self.git(self.repo, "remote", "add", "origin", str(self.home / "origin"))
        self.commit(self.repo, "f", "0\n")
        self.git(self.repo, "push", "-q", "origin", "main")
        self.db = store.connect()
        self.addCleanup(self.db.close)
        self.db.execute("INSERT INTO projects(id,name,root) VALUES('p','p','/')")
        self.db.execute("INSERT INTO contexts(id,project_id,title) VALUES('c','p','話題')")

    def patch(self, patcher):
        self.addCleanup(patcher.stop)
        return patcher.start()

    def git(self, folder, *args):
        return subprocess.run(["git", "-C", str(folder), "-c", "user.name=t", "-c", "user.email=t@example.com", *args],
                              check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, folder, name, text):
        (folder / name).write_text(text)
        self.git(folder, "add", ".")
        self.git(folder, "commit", "-qm", "change " + name)
        return self.git(folder, "rev-parse", "HEAD")

    def work(self, name, sid, text=None):
        """セッション sid の担当が、worktree で f を変えた作業。"""
        path = self.home / name
        self.git(self.repo, "worktree", "add", "-q", "-b", name, str(path), "main")
        self.db.execute("INSERT INTO workers(id,context_id,project_id,cwd,provider,mode) VALUES(?,'c','p',?,'claude','edit')",
                        (name, str(path)))
        self.db.execute("""INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,checkout,
                           parent_session,title,notified) VALUES(?,?,'c',?,'d',?,0,'succeeded',?,?,?,'read')""",
                        ("dispatch-" + name, name, name, "目的: %s を速くする" % name, str(path), sid, "作業" + name))
        if text:
            self.commit(path, "f", text)
        return path

    def land(self, name, *options):
        """GitHub でのマージと同じく、origin の main だけを進める。手元には何も伝わっていない。"""
        before = self.git(self.repo, "rev-parse", "origin/main")
        temp = self.home / ("land-" + name)
        self.git(self.repo, "worktree", "add", "-q", "--detach", str(temp), "origin/main")
        self.git(temp, "merge", "-q", *(options or ("--no-ff", "-m", "Merge " + name)), name)
        if "--squash" in options:
            self.git(temp, "commit", "-qm", "Squash " + name)
        self.git(temp, "push", "-q", "origin", "HEAD:main")
        head = self.git(temp, "rev-parse", "HEAD")
        self.git(self.repo, "worktree", "remove", "--force", str(temp))
        self.git(self.repo, "update-ref", "refs/remotes/origin/main", before)
        return head

    def sweep(self):
        return conflicts.sweep(self.db, Living(self.live))

    def notices(self):
        return self.db.execute("SELECT * FROM conflict_notices ORDER BY rowid").fetchall()

    def told(self, sid):
        """次の発言のときに hook が渡す文。"""
        return notice.take(self.db, sid, "x")

    def fix(self, name, sid, state="succeeded", about=None):
        """知らせの全文を渡して、name の担当に直させる。about は、依頼に入れる文(省けば最後の知らせ)。"""
        did = "fix-%d" % self.db.execute("SELECT count(*) FROM dispatches").fetchone()[0]
        self.db.execute("""INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,checkout,
                           parent_session,title) VALUES(?,?,'c',?,'d',?,0,?,?,?,'直す')""",
                        (did, name, did, about or self.notices()[-1]["body"], state, str(self.home / name), sid))
        return did

    def test_fixing_worker_is_not_reported_to_the_user(self):
        self.work("a", ONE, "a\n")
        self.work("b", TWO, "b\n")
        self.land("a")
        self.sweep()
        self.told(TWO)
        for state in ("succeeded", "waiting_input", "failed"):
            did = self.fix("b", TWO, state)
            text = self.told(TWO)
            self.assertIn("ユーザに知らせず聞かず", text)
            self.assertIn("ほかの依頼が入っていれば、その分はユーザに報告してください", text)
            self.assertTrue(text.endswith("worker result " + did))
        self.fix("b", TWO, about="別の作業")
        self.assertIn("確かめ、ユーザに報告してください", self.told(TWO))
        self.fix("a", TWO)                                              # 衝突 ID を引用した、別の場所の作業
        self.assertIn("確かめ、ユーザに報告してください", self.told(TWO))
        self.fix("b", TWO)
        self.db.execute("UPDATE workers SET mode='inspect' WHERE id='b'")
        self.assertIn("確かめ、ユーザに報告してください", self.told(TWO))

    def test_closed_before_fixing_is_handed_over(self):
        self.work("a", ONE, "a\n")
        b = self.work("b", TWO, "b\n")
        self.land("a")
        self.assertEqual(self.sweep(), [TWO])
        self.told(TWO)
        self.live = set()
        self.assertEqual(self.sweep(), [])                              # 誰も居ない間に終わったと分かる
        self.live = {TWO}
        self.assertEqual(self.sweep(), [TWO])                           # 開き直せば、もう一度
        self.told(TWO)
        self.live = {ONE}
        did = self.fix("b", TWO, "running")
        self.assertEqual(self.sweep(), [])                              # 直す担当がまだ動いている
        self.db.execute("UPDATE dispatches SET state='failed' WHERE id=?", (did,))
        self.assertEqual(self.sweep(), [ONE])
        text = self.told(ONE)
        self.assertIn("この PR の動作確認もマージの可否も、ユーザに聞かない", text)
        self.assertEqual((self.sweep(), [r["session"] for r in self.notices()]), ([], [ONE]))
        self.fix("b", ONE)
        self.git(b, "merge", "-q", "-s", "ours", "-m", "fix", "origin/main")
        self.live = set()
        self.told(ONE), self.told(TWO)                                  # 直す担当の結果の知らせ
        self.assertEqual(self.sweep(), [])
        self.live = {ONE, TWO}
        self.assertEqual((self.sweep(), self.told(ONE), self.told(TWO)), ([], "", ""))      # 直した後は、誰にも知らせない

    def test_session_that_fixed_for_another_is_not_the_owner(self):
        self.work("a", ONE, "a\n")
        b = self.work("b", TWO, "b\n")
        self.land("a")
        self.live = {ONE}
        self.assertEqual(self.sweep(), [ONE])
        self.told(ONE)
        self.fix("b", ONE)
        self.commit(b, "f", "直したつもり\n")
        self.live = {ONE, TWO}                                          # 持ち主が開き直した
        self.assertEqual((self.sweep(), self.notices()[-1]["session"]), ([TWO], TWO))
        self.live = {ONE}
        self.assertEqual(self.sweep(), [ONE])
        self.assertIn("この PR の動作確認もマージの可否も、ユーザに聞かない", self.notices()[-1]["body"])

    def test_commits_before_the_fix_are_not_counted(self):
        self.work("a", ONE, "a\n")
        b = self.work("b", TWO, "b\n")
        self.land("a")
        self.sweep()
        self.told(TWO)
        other = self.fix("b", TWO, "running", about="前からの作業")
        self.commit(b, "f", "途中\n")
        self.assertEqual(self.sweep(), [])
        self.db.execute("UPDATE dispatches SET state='succeeded' WHERE id=?", (other,))
        self.assertEqual((self.sweep(), len(self.notices())), ([], 1))
        self.fix("b", TWO)
        self.commit(b, "f", "直したつもり\n")
        self.assertEqual((self.sweep(), self.notices()[-1]["tries"]), ([TWO], 2))

    def test_pull_request_created_after_the_push_is_found(self):
        self.work("a", ONE, "a\n")
        self.work("b", TWO, "b\n")
        self.git(self.repo, "push", "-q", "origin", "b")
        self.land("a")
        self.open = {"a"}
        self.assertEqual((self.sweep(), self.sweep(), self.asked), ([], [], 1))
        self.open = {"a", "b"}
        self.assertEqual((self.sweep(), self.asked), ([], 1))           # 5分たつまでは調べない
        with patch.object(conflicts, "PULLS_EVERY", 0):
            self.assertEqual(self.sweep(), [TWO])
            self.told(TWO)
            self.open = {"a"}                                           # 閉じて、開き直す
            conflicts._pulls.clear()
            self.assertEqual(self.sweep(), [])
            self.open = {"a", "b"}
            self.assertEqual((self.sweep(), len(self.notices())), ([TWO], 1))

    def test_unpushed_commits_on_the_local_main_do_not_count(self):
        self.work("a", ONE, "a\n")
        self.work("b", TWO, "b\n")
        self.commit(self.repo, "f", "まだ push していない\n")
        self.assertEqual((self.sweep(), self.notices()), ([], []))

    def test_remaining_session_is_told_once(self):
        self.work("a", ONE, "a\n")
        b = self.work("b", TWO, "b\n")
        self.assertEqual(self.sweep(), [])                  # まだ取り込まれていない
        main, head = self.land("a"), self.git(b, "rev-parse", "HEAD")
        (b / "f").write_text("書きかけ\n")

        def local():
            return (b / "f").read_text(), self.git(self.repo, "for-each-ref", "refs/heads"), [
                self.git(folder, "status", "--porcelain") for folder in (self.repo, b)]

        before = local()
        self.assertEqual(self.sweep(), [TWO])
        self.ensure.assert_called_with(TWO)
        self.assertEqual(local(), before)                               # 作業ツリーもブランチも変えない
        self.assertEqual(self.git(self.repo, "rev-parse", "origin/main"), main)
        text = self.told(TWO)
        for part in ("ぶつかったファイル: f\n", "ブランチ b、head " + head, "ブランチ origin/main、head " + main, "作業「作業a」(依頼: a を速くする)",
                     "worker result --json dispatch-a", "worker result --json dispatch-b", "git fetch origin", "git merge origin/main"):
            self.assertIn(part, text)
        self.assertEqual((self.sweep(), self.told(TWO), self.told(ONE)), ([], "", ""))

        # 直したつもりでまだぶつかっていれば、もう1回だけ。別の変更とぶつかれば、新しく数える
        for count, sessions in ((2, [TWO]), (2, [])):
            self.fix("b", TWO)
            self.commit(b, "f", "b%d%s\n" % (count, sessions))
            self.assertEqual(self.sweep(), sessions)
            self.assertEqual([r["tries"] for r in self.notices()], [1, 2])
            self.told(TWO)
        self.git(b, "merge", "-q", "-s", "ours", "-m", "fix", "origin/main")
        self.assertEqual(self.sweep(), [])
        self.assertEqual(self.notices()[-1]["state"], "resolved")
        self.work("c", ONE)
        self.git(self.home / "c", "reset", "-q", "--hard", "origin/main")
        self.commit(self.home / "c", "f", "c\n")
        self.land("c")
        self.assertEqual((self.sweep(), self.notices()[-1]["tries"]), ([TWO], 1))

    def test_merged_side_fixes_when_the_other_is_closed(self):
        self.work("a", ONE, "a\n")
        self.work("b", TWO, "b\n")
        self.live = {ONE}
        self.sweep()
        self.git(self.repo, "worktree", "remove", str(self.home / "b"))     # 終わったセッションの worktree は消える
        self.land("a")
        self.live = set()
        self.assertEqual((self.sweep(), self.notices()), ([], []))      # 直せるセッションが無い
        self.live = {ONE}
        self.assertEqual(self.sweep(), [ONE])
        self.assertIn("先に取り込んだ側のこのセッションが直します", self.told(ONE))

    def test_unread_notice_moves_or_disappears(self):
        self.work("a", ONE, "a\n")
        b = self.work("b", TWO, "b\n")
        self.land("a")
        self.assertEqual(self.sweep(), [TWO])                   # 導入したときに、すでにあった衝突
        self.live = {ONE}
        self.assertEqual(self.sweep(), [ONE])
        self.assertEqual([r["session"] for r in self.notices()], [ONE])
        self.git(b, "merge", "-q", "-s", "ours", "-m", "fix", "origin/main")
        self.assertEqual((self.sweep(), self.told(ONE)), ([], ""))

    def test_only_branches_with_an_open_pull_request(self):
        self.work("a", ONE, "a\n")
        b = self.work("b", TWO, "b\n")
        self.git(self.repo, "branch", "forked", "b")
        self.db.execute("UPDATE dispatches SET notified='read'")
        self.land("a")
        self.open = None
        self.assertEqual((self.sweep(), self.sweep(), self.asked, self.notices()), ([], [], 2, []))     # 毎回調べ直す
        self.open = {"a"}
        self.assertEqual((self.sweep(), self.sweep(), self.asked, self.notices()), ([], [], 3, []))     # 何も変わらなければ調べない
        self.open = {"a", "b"}
        self.commit(b, "f", "b2\n")
        self.assertEqual((self.sweep(), self.sweep(), self.asked), ([TWO], [TWO], 4))
        text = self.told(TWO)
        self.assertIn("`worker send` すれば自動で戻る", text)
        self.assertIn("両立しなければ、main に入った変更に自分の側を合わせ", text)

    def test_unknown_end_is_not_told(self):
        self.work("a", ONE, "a\n")
        self.work("b", TWO, "b\n")
        self.land("a")
        with patch.object(Living, "ended", lambda _, sid: False if sid == ONE else None):
            self.assertEqual((self.sweep(), self.notices()), ([], []))

    def test_squashed_branch_is_finished(self):
        self.work("a", ONE, "a\n")
        self.land("a", "--squash")
        self.git(self.repo, "fetch", "-q", "origin")
        c = self.work("c", ONE)
        self.git(c, "reset", "-q", "--hard", "origin/main")
        self.commit(c, "f", "c\n")
        self.land("c")
        self.work("b", TWO, "b\n")
        self.assertEqual(self.sweep(), [TWO])
        self.assertEqual([r["branch"] for r in self.notices()], ["b"])
        for name in ("a", "c"):
            self.assertIn("worker result --json dispatch-" + name, self.notices()[0]["body"])

    def test_delivery(self):
        self.work("a", ONE, "a\n")
        self.work("b", CODEX, "b\n")
        self.land("a")
        self.live = {ONE, CODEX}
        self.db.execute("UPDATE dispatches SET notified=NULL WHERE id='dispatch-b'")
        self.sweep()
        self.assertEqual(wake.remaining(self.db, CODEX), ["p"])
        # 衝突の文に出てくる担当の ID を、その担当の知らせが届いたものと取り違えない
        row = self.notices()[0]
        text = notice.take(self.db, CODEX, notice.envelope([row["body"]]))
        self.assertEqual(text, notice.message("作業b", "succeeded", "dispatch-b"))
        self.assertEqual(self.notices()[0]["notified"], "sent")
        self.db.execute("UPDATE conflict_notices SET notified=NULL")
        self.assertEqual(workers.conflicts_for(self.db, CODEX), {"conflicts": [row["body"]]})      # worker wait / result
        self.assertEqual((workers.conflicts_for(self.db, CODEX), wake.remaining(self.db, CODEX)), ({}, []))


if __name__ == "__main__":
    unittest.main()
