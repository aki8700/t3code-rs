"""Exercise the installer with isolated system commands, a fake HOME and a Git repo."""

import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import time
import unittest


INSTALLER = Path(__file__).with_name("install-t3d.sh")
DAEMON = """#!/bin/bash
# signature={signature}
case "$1" in
    --version) echo {version} ;;
    status)
        if [[ -e "$HOME/restarted" ]]; then
            [[ "$TEST_HEALTH" == serving || "$TEST_HEALTH" == wait ]]
        else
            [[ "$TEST_HEALTH" == wait ]]
        fi ;;
    monitor) echo 'Active runs: 0 (fixture)' ;;
    *) exit 2 ;;
esac
"""
STUB = r'''#!/bin/bash
set -eu
command=${0##*/}
printf '%s\n' "$command ${1-}" >> "$HOME/calls"
case "$command" in
    security)
        if [[ "$TEST_IDENTITY" == yes ]]; then
            echo '  1) 123ABC "Apple Development: Fixture"'
        fi ;;
    cargo)
        mkdir -p target/release
        cp "$HOME/new-t3d" target/release/t3d ;;
    codesign)
        case "$1" in
            --force) [[ "$3" == 123ABC ]] ;;
            --verify) ;;
            -d)
                signature=$(sed -n '2s/^# signature=//p' "${@: -1}")
                case "$signature" in
                    adhoc)
                        echo 'Signature=adhoc'
                        echo 'TeamIdentifier=not set'
                        echo 'designated => cdhash H"beef"' ;;
                    *)
                        echo "TeamIdentifier=${signature#*:}"
                        echo "designated => identifier \"t3d\" and anchor apple generic and certificate ${signature%:*}" ;;
                esac >&2 ;;
            *) exit 2 ;;
        esac ;;
    launchctl)
        case "$1" in
            print)
                if [[ -e "$HOME/stopping" ]]; then
                    rm "$HOME/stopping"
                elif [[ -e "$HOME/stopped" ]]; then
                    exit 113
                fi
                if [[ "$TEST_HEALTH" == dialog ]]; then
                    echo '    pid = 42'
                fi ;;
            bootout)
                touch "$HOME/stopping" "$HOME/stopped"
                [[ "${TEST_LAUNCHD-}" != busy ]] || exit 36 ;;
            bootstrap)
                if [[ "${TEST_LAUNCHD-}" == busy && ! -e "$HOME/refused" ]]; then
                    touch "$HOME/refused"
                    exit 5
                fi
                [[ ! -e "$HOME/stopping" && -e "$HOME/stopped" ]]
                rm "$HOME/stopped"
                touch "$HOME/restarted" ;;
            kickstart) touch "$HOME/restarted" ;;
            *) exit 2 ;;
        esac ;;
    osascript) printf '%s\n' "$2" >> "$HOME/calls" ;;
    sleep) ;;
    *) exit 2 ;;
esac
'''


class InstallT3d(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.repo = root / "repo"
        self.home = root / "home with space"
        stub_bin = root / "stub-bin"
        for path in (self.repo / "scripts", self.home / ".local/bin", stub_bin):
            path.mkdir(parents=True)
        self.dest = self.home / ".local/bin/t3d"
        self.log = self.home / ".t3-rs/logs/install-t3d.log"
        self.calls = self.home / "calls"
        self.calls.touch()
        self.env = dict(
            os.environ,
            HOME=str(self.home),
            PATH=f"{stub_bin}{os.pathsep}{os.environ['PATH']}",
            GIT_CONFIG_NOSYSTEM="1",
            GIT_CONFIG_GLOBAL=os.devnull,
            TEST_IDENTITY="yes",
            TEST_HEALTH="serving",
        )
        stub = stub_bin / "stub"
        self.executable(stub, STUB)
        for name in ("cargo", "codesign", "security", "launchctl", "osascript", "sleep"):
            (stub_bin / name).symlink_to(stub)
        # Replace absolute command names only in the disposable copy. The installer
        # continues to use the system binaries even when the caller changes PATH.
        script = INSTALLER.read_text()
        for name in ("codesign", "security", "launchctl", "osascript"):
            script = script.replace(f"/usr/bin/{name}", name).replace(f"/bin/{name}", name)
        self.installer = self.repo / "scripts/install-t3d.sh"
        self.executable(self.installer, script)
        (self.repo / ".gitignore").write_text("/target/\n")
        (self.repo / "tracked").write_text("clean\n")
        self.git("init", "-q", "-b", "trunk")
        self.git("add", ".")
        self.commit("base")
        self.base = self.git("rev-parse", "HEAD")
        self.commit("build")
        self.head = self.git("rev-parse", "HEAD")
        self.write_daemon(self.dest, self.base)
        self.write_daemon(self.home / "new-t3d", self.head)
        plist = self.home / "Library/LaunchAgents/com.local.t3code-rs.plist"
        plist.parent.mkdir(parents=True)
        plist.touch()

    @staticmethod
    def executable(path, content):
        path.write_text(content)
        path.chmod(0o755)

    def write_daemon(self, path, revision=None, signature="development:TEAM"):
        version = f"t3-cli 0.1.0 ({revision})" if revision else "t3-cli 0.1.0"
        self.executable(path, DAEMON.format(signature=signature, version=shlex.quote(version)))

    def git(self, *args):
        return subprocess.check_output(
            ["git", *args], cwd=self.repo, env=self.env, text=True
        ).strip()

    def commit(self, message):
        self.git("-c", "user.email=fixture@example.invalid", "-c", "user.name=Fixture",
                 "commit", "-qm", message, "--allow-empty")

    def install(self, *args):
        return subprocess.run(
            ["bash", self.installer, *args], env=self.env, capture_output=True, text=True,
            timeout=15,
        )

    def assert_installed_with_backup(self, previous):
        self.assertEqual(self.dest.read_text(), (self.home / "new-t3d").read_text())
        self.assertEqual(Path(f"{self.dest}.previous").read_text(), previous)

    def assert_refused_before_build(self, result):
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertNotIn("cargo build", self.calls.read_text())
        self.assertNotIn("codesign --force", self.calls.read_text())

    def test_ancestor_keeps_one_backup_and_kickstarts(self):
        previous = self.dest.read_text()
        Path(f"{self.dest}.previous").write_text("older")
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_installed_with_backup(previous)
        self.assertIn("launchctl kickstart", self.calls.read_text())
        self.assertNotIn("launchctl bootout", self.calls.read_text())

    def test_divergence_lists_lost_commit_and_requires_override(self):
        self.git("checkout", "-qb", "other", self.base)
        self.commit("feature-to-lose")
        self.write_daemon(self.dest, self.git("rev-parse", "HEAD"))
        previous = self.dest.read_text()
        self.git("checkout", "-q", "trunk")
        result = self.install()
        self.assert_refused_before_build(result)
        self.assertIn("feature-to-lose", result.stderr)
        self.assertEqual(self.dest.read_text(), previous)
        result = self.install("--allow-downgrade")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_installed_with_backup(previous)

    def test_dirty_tree_cannot_be_installed(self):
        (self.repo / "tracked").write_text("dirty\n")
        result = self.install("--allow-downgrade")
        self.assert_refused_before_build(result)
        self.assertIn("dirty", result.stderr)

    def test_refuses_missing_signing_identity(self):
        self.env["TEST_IDENTITY"] = "no"
        previous = self.dest.read_text()
        result = self.install()
        self.assert_refused_before_build(result)
        self.assertIn("signing identity", result.stderr)
        self.assertEqual(self.dest.read_text(), previous)

    def test_refuses_ad_hoc_output_after_signing(self):
        self.write_daemon(self.home / "new-t3d", self.head, "adhoc")
        previous = self.dest.read_text()
        result = self.install()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("lacks a certificate-backed signature", result.stderr)
        self.assertEqual(self.dest.read_text(), previous)
        self.assertNotIn("launchctl", self.calls.read_text())

    def test_boots_out_on_requirement_or_team_change(self):
        for signature in ("adhoc", "developer-id:TEAM", "development:OTHER"):
            with self.subTest(signature=signature):
                self.write_daemon(self.dest, self.base, signature)
                previous = self.dest.read_text()
                self.calls.write_text("")
                (self.home / "restarted").unlink(missing_ok=True)
                result = self.install()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assert_installed_with_backup(previous)
                launchctl = [line for line in self.calls.read_text().splitlines()
                             if line.startswith("launchctl ")]
                self.assertIn("launchctl bootout", launchctl)
                bootout = launchctl.index("launchctl bootout")
                self.assertEqual(launchctl[bootout + 1:bootout + 4],
                                 ["launchctl print", "launchctl print", "launchctl bootstrap"])
                self.assertNotIn("launchctl kickstart", launchctl)

    def test_busy_launchd_does_not_leave_the_agent_stopped(self):
        self.env["TEST_LAUNCHD"] = "busy"
        self.write_daemon(self.dest, self.base, "adhoc")
        previous = self.dest.read_text()
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_installed_with_backup(previous)
        self.assertFalse((self.home / "stopped").exists())
        self.assertIn("restarted OK", self.log.read_text())

    def test_legacy_version_warns_and_continues(self):
        self.write_daemon(self.dest)
        previous = self.dest.read_text()
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("warning: installed t3d commit is unknown", result.stderr)
        self.assert_installed_with_backup(previous)

    def test_failed_health_keeps_new_version_and_reports_process_state(self):
        for health, message in (("dialog", "permission dialog"), ("dead", "no process")):
            with self.subTest(health=health):
                self.env["TEST_HEALTH"] = health
                self.calls.write_text("")
                if self.log.exists():
                    self.log.write_text("")
                self.write_daemon(self.dest, self.base)
                previous = self.dest.read_text()
                result = self.install()
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assert_installed_with_backup(previous)
                log = self.log.read_text()
                self.assertIn(message, log)
                self.assertIn("rollback:", log)
                self.assertIn(message, self.calls.read_text())

    def test_waits_for_idle_and_uses_the_same_restart_path(self):
        self.env["TEST_HEALTH"] = "wait"
        self.write_daemon(self.dest, self.base, "adhoc")
        previous = self.dest.read_text()
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("scheduled after active runs finish", result.stdout)
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if "osascript -e" in self.calls.read_text():
                break
            time.sleep(0.02)
        self.assert_installed_with_backup(previous)
        self.assertIn("launchctl bootstrap", self.calls.read_text())
        self.assertIn("restarted OK", self.log.read_text())


if __name__ == "__main__":
    unittest.main()
