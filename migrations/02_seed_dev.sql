-- DEV-ONLY SEED. NEVER RUN IN PRODUCTION.
-- This file inserts deterministic test fixtures for local development and
-- demos only. It must never be applied to a prod database (it creates known
-- device tokens and placeholder password hashes).
-- Guard: apply only to a scratch/dev database, never prod.

-- Device token hashes below are sha256("dev-token-<n>") hex digests, i.e. the
-- plaintext test token for device DEV-00<n> is "dev-token-<n>".
-- Derived with:
--   python3 -c "import hashlib; print(hashlib.sha256(b'dev-token-1').hexdigest())"
-- (repeat for n = 1..30).

-- Staff users. Password hashes are placeholders, NOT real argon2 hashes:
-- TODO: replace 'TODO-argon2' markers with real `argon2` password hashes
-- generated at dev-setup time; these rows exist only so FK references
-- (sessions.created_by) resolve in a scratch database.
INSERT INTO users (username, password_hash, role) VALUES
  ('instructor', 'TODO-argon2-instructor-placeholder', 'instructor'),
  ('volunteer',  'TODO-argon2-volunteer-placeholder',  'volunteer')
ON CONFLICT (username) DO NOTHING;

-- 30 pseudonymous participants P-0001..P-0030.
INSERT INTO participants (code) VALUES
  ('P-0001'), ('P-0002'), ('P-0003'), ('P-0004'), ('P-0005'),
  ('P-0006'), ('P-0007'), ('P-0008'), ('P-0009'), ('P-0010'),
  ('P-0011'), ('P-0012'), ('P-0013'), ('P-0014'), ('P-0015'),
  ('P-0016'), ('P-0017'), ('P-0018'), ('P-0019'), ('P-0020'),
  ('P-0021'), ('P-0022'), ('P-0023'), ('P-0024'), ('P-0025'),
  ('P-0026'), ('P-0027'), ('P-0028'), ('P-0029'), ('P-0030')
ON CONFLICT (code) DO NOTHING;

-- 30 devices; token_hash = sha256("dev-token-<n>"); plaintext test token
-- for device DEV-00<n> is "dev-token-<n>".
INSERT INTO devices (hw_id, token_hash) VALUES
  ('DEV-0001', '0c4f7aa2e2cc6e49b1ce7d8c9acb511d3799ee2704fb547e42380047f594956e'),
  ('DEV-0002', 'aeb8f52cee131d195089a46f248e625db3750f8605b7f9dfd50664163ac3c0d9'),
  ('DEV-0003', '234dd1abce9823f78c57c46507df42d6768e3bd054a4a82f6e0de067c7282ffc'),
  ('DEV-0004', '27a99148c0b6b6223cec8aa8c74f59e9095fde5c729500117fd3a2291591ba7d'),
  ('DEV-0005', '98923d0db9da1013c191af9bc62b42aa33cee20fbc03e6ce3e7fe1221440914b'),
  ('DEV-0006', '37c27e9e3f3704681ea48c333a4b0086498201f23ea4595c2a2d7a3681058bc6'),
  ('DEV-0007', 'd6c1394e6f082175ce6078d8dfa95c34abc48afbf06b940f59fc68c919f4840a'),
  ('DEV-0008', '59243ae49a555ca91d0fe491bfeefa704bb494850e1940c39665b9b87fe34976'),
  ('DEV-0009', '314e8aacfa94caee16e025a5caf10ba1342fcb51b0add1d36a15a92566df4e0c'),
  ('DEV-0010', 'd3c801a54f32744878b25d5c4e4c81604190dc05f6e5e4e21e7ca825ca783a73'),
  ('DEV-0011', 'ac06c5e8a5a96e2df14d0c31e1a232d7118eabad01b8df81e7f08598689fb760'),
  ('DEV-0012', 'd316c23f2ba6b87e0d008168bac617e9db54c9ce1ed1ae7dc9a77507e562a4d6'),
  ('DEV-0013', 'f5cec2387ccc60fccc5885a7b340cbc2c9311836346960a2690d425f13d25dec'),
  ('DEV-0014', 'e0caf9a7010e0dfe70ee5abf8ae778436f51b83a4751f3daa4be2cc7d436d6e9'),
  ('DEV-0015', '9db222791412d92441df3cbef9775567607731a75fd14247c4c3b6b30a422e8b'),
  ('DEV-0016', 'bd13d3a4d9b7dd0595fdaac2a768fb0812eebcf6b9f1535661a135e6a9758c33'),
  ('DEV-0017', '0f6bd68112e22d00413e9f3e3a22b35683a69e25dbcbc746a74285f56dd025c9'),
  ('DEV-0018', '5135c33521710d2bb16144d3b9dcdca4f4311f9ade53f1f10df10f00b3a8619f'),
  ('DEV-0019', '8f056d0f2dd38aa4b8afdddb0521636c4c54409b0ec39dc488d9d1db34619595'),
  ('DEV-0020', 'a88be17567eb150e0cc02f403361cfeeae5b62f7244f32207ee329da6ccf7811'),
  ('DEV-0021', '299e5ccc27378a69f3fe4f54bb971be8c91d61c98cab953766a9c13f10c9424a'),
  ('DEV-0022', 'c7043e78b225e4e932f3374561e91e7c804cea3b867a13ebe273f37d61c279d9'),
  ('DEV-0023', 'c96f81b6f1645b480f621aa36a013f29b06ecfbf711dcf029dc70191db4350d8'),
  ('DEV-0024', '2858d2eb17282c0faee433c62796199dc9da3934300b00e5622a18739bade888'),
  ('DEV-0025', '0d2a6ea964bc3b1e8ebebc541475d0c9a29633ccf92e60651b311025f390d5b9'),
  ('DEV-0026', '97896fb73f36edc16f5118395d0fd28c9bc1110e401f6b08630c347cfef922de'),
  ('DEV-0027', '569037b95c9cb01c964c3479a336d79255b36ea5fa39a8eaa6c6d91e8192b4b2'),
  ('DEV-0028', '759766509c5a11930195a936fb6899df5db5a69a3f2fb8b4797cba1648ed05bf'),
  ('DEV-0029', '4862f1eebde51cc1e99fdf7f0eb19164d83e59011d408189c052a2e6afc01239'),
  ('DEV-0030', '096e405c9ece574e1897540ddecf0b505d36b73c5e60784a8fe18732491694ba')
ON CONFLICT (hw_id) DO NOTHING;

-- One open session (ended_at NULL; one_open_session index permits exactly one).
INSERT INTO sessions (started_at, ended_at, created_by, block, notes)
SELECT now(), NULL, (SELECT id FROM users WHERE username = 'instructor'), 'warmup', 'dev seed session'
WHERE NOT EXISTS (SELECT 1 FROM sessions WHERE ended_at IS NULL);
