# Test fixtures

`smtp-test-ca.pem` (a test certificate authority), and `smtp-test-cert.pem` /
`smtp-test-key.pem` (a `localhost` server certificate it signed): used ONLY by
the SMTP tests (tests/api.rs). The CA's own key was thrown away. It is public on
purpose and protects nothing. Never use it for a real server.
