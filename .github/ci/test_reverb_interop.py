"""Failure-path contracts for the real Reverb supervisor's OS boundary."""
import ctypes
import importlib.util
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location(
    "reverb_interop", Path(__file__).with_name("reverb-interop.py"))
interop = importlib.util.module_from_spec(spec)
spec.loader.exec_module(interop)


class CleanupTests(unittest.TestCase):
    def resources(self):
        server = Mock()
        server.pid = 123
        server.poll.return_value = None
        reader = Mock()
        reader.is_alive.return_value = False
        return server, reader

    def test_terminate_failure_still_waits_and_cleans_remaining_resources(self):
        server, reader = self.resources()
        server.terminate.side_effect = OSError("terminate denied")
        errors = interop.cleanup_server(server, reader)
        self.assertEqual(errors, ["terminate: terminate denied"])
        server.wait.assert_called_once_with(timeout=10)
        reader.join.assert_called_once_with(timeout=5)
        server.stdout.close.assert_called_once_with()

    def test_wait_failure_does_not_skip_reader_or_pipe_cleanup(self):
        server, reader = self.resources()
        server.wait.side_effect = OSError("wait unavailable")
        errors = interop.cleanup_server(server, reader)
        self.assertEqual(errors, ["wait: wait unavailable"])
        reader.join.assert_called_once_with(timeout=5)
        server.stdout.close.assert_called_once_with()

    def test_kill_failure_still_waits_and_aggregates_later_failures(self):
        server, reader = self.resources()
        server.wait.side_effect = [subprocess.TimeoutExpired("reverb", 10),
                                   OSError("wait unavailable")]
        server.kill.side_effect = OSError("kill denied")
        reader.join.side_effect = RuntimeError("join unavailable")
        server.stdout.close.side_effect = OSError("close denied")
        errors = interop.cleanup_server(server, reader)
        self.assertEqual(errors, ["kill: kill denied", "wait: wait unavailable",
                                  "reader join: join unavailable", "stdout close: close denied"])
        self.assertEqual(server.wait.call_count, 2)
        server.kill.assert_called_once_with()
        server.stdout.close.assert_called_once_with()

    def test_live_reader_is_reported_and_pipe_still_closes(self):
        server, reader = self.resources()
        reader.is_alive.return_value = True
        self.assertEqual(interop.cleanup_server(server, reader),
                         ["server output reader did not terminate"])
        server.stdout.close.assert_called_once_with()

    def test_successful_cleanup_has_no_errors(self):
        server, reader = self.resources()
        self.assertEqual(interop.cleanup_server(server, reader), [])
        server.kill.assert_not_called()

    def test_main_wait_failure_preserves_error_and_attempts_later_cleanup(self):
        server, reader = self.resources()
        server.wait.side_effect = OSError("wait unavailable")
        artifact = '{"reason":"compiler-artifact","target":{"name":"reverb_fixture"},"executable":"fixture"}'
        with patch.object(interop, "checked", side_effect=[artifact, ValueError("original test failure")]), \
                patch.object(interop.subprocess, "Popen", return_value=server), \
                patch.object(interop.threading, "Thread", return_value=reader), \
                patch.object(interop.queue, "Queue") as pending, \
                patch.object(interop.tempfile, "TemporaryDirectory") as directory:
            pending.return_value.get.return_value = "ws://127.0.0.1:12345"
            directory.return_value.__enter__.return_value = "owned-fixture"
            with self.assertRaises(RuntimeError) as raised:
                interop.main()
        self.assertEqual(str(raised.exception), "wait: wait unavailable")
        self.assertIsInstance(raised.exception.__context__, ValueError)
        self.assertEqual(str(raised.exception.__context__), "original test failure")
        reader.join.assert_called_once_with(timeout=5)
        server.stdout.close.assert_called_once_with()


@unittest.skipUnless(sys.platform == 'linux', 'Real session lifecycle requires Linux')
class ProcessTreeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # This dedicated test process adopts only its fixture orphans, then reaps exact IDs.
        cls.libc = ctypes.CDLL(None, use_errno=True)
        previous = ctypes.c_int()
        if cls.libc.prctl(37, ctypes.byref(previous), 0, 0, 0):
            raise OSError(ctypes.get_errno(), 'PR_GET_CHILD_SUBREAPER')
        cls.previous_subreaper = previous.value
        if cls.libc.prctl(36, 1, 0, 0, 0):
            raise OSError(ctypes.get_errno(), 'PR_SET_CHILD_SUBREAPER')

    @classmethod
    def tearDownClass(cls):
        if cls.libc.prctl(36, cls.previous_subreaper, 0, 0, 0):
            raise OSError(ctypes.get_errno(), 'restore child subreaper')

    def identities(self, directory):
        return [json.loads(p.read_text()) for p in directory.glob('*.json')]

    def present(self, item):
        try:
            fields = Path('/proc', str(item['pid']), 'stat').read_text().rsplit(')', 1)[1].split()
            return fields[19] == item['start']
        except FileNotFoundError:
            return False

    def reap(self, identities):
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            for item in identities:
                try:
                    os.waitpid(item['pid'], os.WNOHANG)
                except ChildProcessError:
                    pass  # The real supervisor already reaped its own direct children.
            remaining = [p for p in identities if self.present(p)]
            if not remaining:
                return []
            time.sleep(.01)
        return remaining

    def fallback_cleanup(self, directory):
        identities = self.identities(directory)
        for item in identities:
            if not self.present(item):
                continue
            try:
                descriptor = os.pidfd_open(item['pid'])
                try:
                    if self.present(item):
                        signal.pidfd_send_signal(descriptor, signal.SIGKILL)
                finally:
                    os.close(descriptor)
            except ProcessLookupError:
                pass  # Exact fixture exited between observation and pidfd acquisition.
        remaining = self.reap(identities)
        print(json.dumps({'fixture_cleanup': identities, 'remaining': remaining}), flush=True)
        self.assertEqual(remaining, [], 'Test finally must not leak even against the broken helper')

    def scenario(self, mode, reject_term=False):
        fixture = Path(__file__).with_name('process_tree_fixture.py').resolve()
        original_checked = interop.checked
        with tempfile.TemporaryDirectory(prefix='lighthouse-tree-test-') as name:
            directory = Path(name)
            app = directory / 'fixture-app'
            shutil.copyfile(fixture, app)
            app.chmod(0o700)
            def command(args, env, timeout=600):
                if args[1] == 'build':
                    return json.dumps({'reason': 'compiler-artifact',
                                       'target': {'name': 'reverb_fixture'}, 'executable': str(app)})
                return original_checked([sys.executable, str(fixture), 'root', name, mode],
                                        env, timeout=2)
            sender_errors = []
            def interrupt_after_ready():
                deadline = time.monotonic() + 5
                while not (directory / 'ready').exists():
                    if time.monotonic() >= deadline:
                        sender_errors.append('fixture readiness deadline')
                        return
                    time.sleep(.01)
                os.kill(os.getpid(), signal.SIGTERM if mode == 'terminate' else signal.SIGINT)
            original_killpg = os.killpg
            def group_signal(group, sig):
                if reject_term and sig == signal.SIGTERM:
                    raise PermissionError('injected TERM refusal')
                original_killpg(group, sig)
            sender = None
            try:
                if mode in ('interrupt', 'terminate'):
                    sender = threading.Thread(target=interrupt_after_ready)
                    sender.start()
                started = time.monotonic()
                expected = KeyboardInterrupt if mode == 'interrupt' else subprocess.TimeoutExpired
                if mode == 'terminate':
                    expected = InterruptedError
                if mode == 'orphan':
                    expected = RuntimeError
                with patch.object(interop, 'checked', side_effect=command), \
                        patch.dict(os.environ, LIGHTHOUSE_PROCESS_TEST_DIR=name), \
                        patch.object(interop.os, 'killpg', side_effect=group_signal), \
                        patch.object(tempfile, 'tempdir', name):
                    with self.assertRaises(expected) as raised:
                        interop.main()
                if reject_term:
                    self.assertIn('injected TERM refusal', '\n'.join(raised.exception.__notes__))
                self.assertLess(time.monotonic() - started, 10, 'Supervisor must return within its total budget')
                self.assertTrue((directory / 'ready').exists(), 'Real grandchild synchronized before cancellation')
                identities = self.identities(directory)
                self.assertEqual({p['role'] for p in identities}, {'root', 'child', 'grandchild', 'server'})
                remaining = self.reap(identities)
                self.assertEqual(remaining, [], 'Cargo descendants must be gone before main returns')
                self.assertFalse(list(directory.glob('lighthouse-reverb-*')), 'Later application cleanup must run')
                print(json.dumps({'mode': mode, 'owned': identities, 'gone': True,
                                  'later_server_and_tmp_cleanup': True}), flush=True)
            finally:
                try:
                    if sender is not None:
                        sender.join(timeout=6)
                        self.assertFalse(sender.is_alive())
                        self.assertEqual(sender_errors, [])
                finally:
                    self.fallback_cleanup(directory)

    def test_timeout_cleans_tree_before_later_main_cleanup(self):
        self.scenario('timeout')

    def test_interruption_cleans_tree_before_later_main_cleanup(self):
        self.scenario('interrupt')

    def test_exited_root_does_not_hide_stdout_holding_orphans(self):
        self.scenario('orphan')

    def test_sigterm_cleans_tree_before_later_main_cleanup(self):
        self.scenario('terminate')

    def test_term_failure_still_kills_tree_and_preserves_original_timeout(self):
        self.scenario('timeout', reject_term=True)


class PlatformTests(unittest.TestCase):
    def test_unsupported_platform_rejects_before_any_launch_or_directory(self):
        with patch.object(interop.sys, 'platform', 'win32'), \
                patch.object(interop.subprocess, 'Popen') as launch, \
                patch.object(interop.tempfile, 'TemporaryDirectory') as directory, \
                patch.object(interop.tempfile, 'TemporaryFile') as capture:
            for call in (interop.main, lambda: interop.checked(['unused'], {})):
                with self.assertRaisesRegex(RuntimeError, 'requires Linux'):
                    call()
            launch.assert_not_called()
            directory.assert_not_called()
            capture.assert_not_called()

    @unittest.skipUnless(sys.platform == 'linux', 'Linux group primitives')
    def test_changed_anchor_refuses_all_group_signals_but_still_waits(self):
        child = Mock(pid=123)
        with patch.object(interop, 'process_stat', return_value=('Z', 999, 999, 'foreign')), \
                patch.object(interop, 'live_group_members', return_value=[]), \
                patch.object(interop.os, 'killpg') as group_signal:
            errors = interop.cleanup_command(child, 'owned')
        self.assertEqual(len(errors), 2)
        self.assertTrue(all('anchor changed' in error for error in errors))
        group_signal.assert_not_called()
        child.wait.assert_called_once_with(timeout=2)


if __name__ == "__main__":
    unittest.main()
