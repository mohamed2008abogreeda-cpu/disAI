# Bot Fleet Operations Runbook

## 1. First-run wizard
1. Download the static `x86_64-unknown-linux-musl` `fleet` binary from the GitHub Actions release artifact.
2. Generate the encryption master key **once** and store it in your password manager:
   ```sh
   ./fleet init
   ```
3. Set environment variables in the host panel (marked secret):
   - `FLEET_MASTER_KEY` — output of `fleet init`
   - `FLEET_BACKUP_KEY` — 32-byte base64 key stored **outside** Google Drive (`openssl rand -base64 32`)
   - `FLEET_PROFILE=lite` (Free tier) or `FLEET_PROFILE=full` (paid tier)
   - `FLEET_LISTEN_ADDR=0.0.0.0:8080`
   - `FLEET_DATABASE_URL=sqlite://fleet.db?mode=rwc`
4. Start `./fleet`, complete owner account setup, and enrol mandatory TOTP 2FA.

## 2. Renewing the Free plan (Bot-Hosting.net)
- Free plans require manual renewal every **4 days**.
- The built-in `ops.renewal_reminder` job DMs the owner every **3 days** before expiry.
- Keep `FLEET_BACKUP_KEY` saved outside the host in case a missed renewal wipes ephemeral storage.

## 3. Restoring an encrypted backup
1. Ensure `FLEET_BACKUP_KEY` matches the key used when the backup was encrypted.
2. Set `FLEET_GDRIVE_ACCESS_TOKEN` (and optional `FLEET_GDRIVE_FOLDER_ID`).
3. Open **Dashboard → Memory & Profiles → Backups**, pick the snapshot, and trigger **Restore** (requires `memory.archive.restore`).
4. Verify restored entries and note that `/forget-me` purge requests are re-applied on restore / next rotation.

## 4. Rotating a bot or provider token
1. Open **Dashboard → Bots** (or **Models & Providers → Secrets**).
2. Store the new token (encrypted at rest with AES-256-GCM; never logged).
3. Restart only the affected bot from the dashboard — other bots stay online.
4. Revoke the old token in the Discord Developer Portal or provider dashboard.

## 5. Moving a service from all-in-one to split gRPC mode
1. Start the target service (e.g. `voice`) as its own process serving its `fleet.<service>.v1` gRPC endpoint (verified by identical contract tests on `in_process` and `grpc`).
2. Configure TLS/mTLS or a shared internal secret between `fleet` and the split service.
3. Point the `fleet` client configuration at the remote gRPC URI (`GrpcVoiceClient::connect(...)`) — no business-logic code changes are required.
