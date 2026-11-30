# Test fixtures

`smtp-test-cert.pem` / `smtp-test-key.pem`: a self-signed certificate for
`localhost`, used ONLY by the SMTP tests (tests/api.rs). It is public on
purpose and protects nothing. Never use it for a real server.
