-- How the sealed secret authenticates: the IMAP/SMTP password, or the
-- OAuth2 refresh token of a Google account.
ALTER TABLE account ADD COLUMN auth_method TEXT NOT NULL DEFAULT 'password'
    CHECK (auth_method IN ('password', 'oauth_google'));
