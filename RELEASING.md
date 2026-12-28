# Make a release

A tag with a version, for example `v1.2.3`, starts the workflow `.github/workflows/release.yml`. It builds the app, signs it, sends it to Apple and publishes it on GitHub Releases.

## Each release

1. Change `version` in `Cargo.toml` and run `cargo check`, which also changes `Cargo.lock`.
2. Merge the change to `main` and wait until the checks pass.
3. Push a tag with the same version to this commit:

```sh
git switch main && git pull
git tag v0.1.0
git push origin v0.1.0
```

If the tag and `Cargo.toml` have different versions, the workflow fails and publishes nothing. If a step fails for another reason, run the failed jobs again in GitHub Actions.

## The files of a release

The names never change, so that the links always lead to the newest release:

- `https://github.com/fslzrr/hilera/releases/latest/download/Hilera-macos-arm64.dmg`: the app. Apple notarizes the app and the DMG file.
- `https://github.com/fslzrr/hilera/releases/latest/download/SHA256SUMS`: the checksum of the DMG file.

To find the newest version, read `tag_name` at `https://api.github.com/repos/fslzrr/hilera/releases/latest`.

Installed apps use these things to update themselves. If you change one of them, older versions cannot install the new release:

- the address of the repository, the form of the tag (`v1.2.3`) and the name of the DMG file
- the name `Hilera.app` in the DMG file and the bundle ID `com.fslzrr.hilera`
- the team ID `96LNKVKKG5` of the certificate. A new certificate of the same team works.

The file `macos/update-requirement.txt` has the rule for the signature. The app uses it before an update, and `make-dmg.sh` tests each release with it before the release is public. The code of the updater is in `crates/hilera-app/src/update.rs` and `crates/hilera-app/src/update/macos.rs`.

## One time: the certificate and the secrets

You need a paid membership of the Apple Developer Program. Only the account holder can create the certificate.

1. In Xcode, open "Settings", "Accounts", your team and "Manage Certificates". Click "+" and then "Developer ID Application".
2. In Keychain Access, find the certificate "Developer ID Application". Export it with its private key as `certificate.p12` and choose a password.
3. In [App Store Connect](https://appstoreconnect.apple.com/access/integrations/api), open "Users and Access", "Integrations" and "Team Keys". Create a key with the role "Developer" and download it. Apple lets you download it only one time.
4. In the folder with the two files, run these commands. The commands without `<` and `|` ask you for the value:

```sh
base64 -i certificate.p12 | gh secret set MACOS_CERTIFICATE --repo fslzrr/hilera
gh secret set MACOS_CERTIFICATE_PASSWORD --repo fslzrr/hilera
gh secret set NOTARY_KEY --repo fslzrr/hilera < AuthKey_<key ID>.p8
gh secret set NOTARY_KEY_ID --repo fslzrr/hilera
gh secret set NOTARY_ISSUER --repo fslzrr/hilera
```

5. Move the two files to a safe place, for example a password manager, and delete them from the folder.

`NOTARY_KEY_ID` is the "Key ID" of the key. `NOTARY_ISSUER` is the "Issuer ID" above the list of keys.

## Test the DMG file without a certificate

A pull request that changes the files of a release builds the DMG file, but it signs and publishes nothing. On your computer, run these commands:

```sh
cargo build --release --locked
cargo install cargo-about --version 0.9.3 --locked --features cli
cargo about generate --locked --fail about.hbs --output-file target/Licenses.html
macos/make-app.sh --copy target/Licenses.html target/release/hilera target
macos/make-dmg.sh target/Hilera.app target/dmg
```

The folder `target/dmg` must not exist before. The app of this DMG file has only a local signature, so macOS blocks it on another computer.
