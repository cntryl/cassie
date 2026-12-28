"""Fake transport and cleanup controls for the analytical worker."""

from queue import Empty
from tempfile import TemporaryFile
from unittest import TestCase
from unittest.mock import Mock, patch

from . import relational_scale_skew_duckdb as worker


class DuckdbTransportTests(TestCase):
    def fixture(self):
        process = Mock()
        process.poll.return_value = None
        stderr = self.enterContext(TemporaryFile())
        stderr.write(b"a" * 4000 + b"DuckDB diagnostic tail")
        stderr.flush()
        with patch.object(worker, "Thread"):
            transport = worker.DuckdbWorker(process, "exact-container-id", stderr)
        transport.responses = Mock()
        return transport, process

    def test_timeout_reaps_cli_and_removes_exact_container_once_with_sticky_failure(self):
        transport, process = self.fixture()
        transport.responses.get.side_effect = Empty()
        with patch.object(worker, "docker") as docker:
            with self.assertRaisesRegex(RuntimeError, "timed out") as first:
                transport.receive()
            with self.assertRaises(RuntimeError) as second:
                transport.request(action="load")
            transport.close()

        self.assertEqual(str(first.exception), str(second.exception))
        self.assertTrue(str(first.exception).endswith("DuckDB diagnostic tail"))
        self.assertLess(len(str(first.exception)), 3200)
        transport.responses.get.assert_called_once()
        process.stdin.write.assert_not_called()
        process.kill.assert_called_once()
        process.wait.assert_called_once()
        docker.assert_called_once_with("container", "rm", "--force", "exact-container-id", timeout=10)

    def test_invalid_json_and_eof_make_request_failure_sticky(self):
        for response in (ValueError("bad JSON"), None):
            with self.subTest(response=response):
                transport, process = self.fixture()
                transport.responses.get.return_value = response
                with patch.object(worker, "docker") as docker:
                    with self.assertRaisesRegex(RuntimeError, "valid response"):
                        transport.request(action="answer")
                    with self.assertRaisesRegex(RuntimeError, "valid response"):
                        transport.request(action="answer")
                process.stdin.write.assert_called_once()
                transport.responses.get.assert_called_once()
                docker.assert_called_once()

    def test_accepts_exact_already_removed_container_but_reports_real_cleanup_failure(self):
        for message, cleanup_failed in (
            ("Error response from daemon: No such container: exact-container-id", False),
            ("Error response from daemon: No such container: some-other-container", True),
            ("permission denied talking to the Docker daemon", True),
        ):
            with self.subTest(message=message):
                transport, process = self.fixture()
                process.stdin.write.side_effect = BrokenPipeError()
                with patch.object(worker, "docker", side_effect=RuntimeError(message)):
                    with self.assertRaisesRegex(RuntimeError, "could not send") as raised:
                        transport.request(action="load")
                self.assertEqual("cleanup failed" in str(raised.exception), cleanup_failed)
                process.wait.assert_called_once()
                transport.responses.get.assert_not_called()
