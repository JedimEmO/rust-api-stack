# Test keys

Key pairs for the tests in this crate, generated with `openssl genpkey`.
They are public, so never use one outside a test.

`rsa-weak.pem` is a 1024-bit RSA key; the tests use it to check that short RSA keys are refused.
