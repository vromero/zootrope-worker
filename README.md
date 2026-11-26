# Zootrope Worker

Zootrope Worker connects a Windows PC running ComfyUI or the Blender bridge to a Zootrope dashboard. Download the Windows x64 executable and notices from [Releases](https://github.com/vromero/zootrope-worker/releases).

## Get started

Open the executable, enter your dashboard address, and choose **Pair in browser**. On the dashboard, select **Pair this worker**. The app saves the pairing on this PC and reconnects on later launches. Run the executable from a writable folder to install updates from the app. Check license and dependency notices included in a released executable by running:

```powershell
.\zootrope-worker.exe --write-license-notices .\worker-licenses.txt
```

Build and test on Windows with the Rust MSVC toolchain and Windows SDK installed:

```powershell
cargo test --locked
cargo build --locked --release
```

The legacy command-line worker remains available through `node windows-worker.mjs`. Pair it using a one-time code from the dashboard.

## License

Victor Romero makes the worker source available under [PolyForm Noncommercial 1.0.0](LICENSE). [NOTICE](NOTICE) contains the worker copyright notice. Dependencies and bundled third-party material retain their own terms. For use outside the public license, request a separate license from [Victor Romero](https://github.com/vromero) before use. Use the email listed on his profile if available, or open a licensing inquiry without sharing confidential details.

See [CONTRIBUTING.md](CONTRIBUTING.md) for the copyright assignment process.

## Maintainer releases

Store the Ed25519 private PEM in the worker repository's `ZOOTROPE_UPDATE_SIGNING_KEY` Actions secret, with a secure backup. Store the matching 32-byte public key as lowercase hex in its `ZOOTROPE_UPDATE_PUBLIC_KEY` Actions variable. Generate a key outside the checkout using OpenSSL:

```sh
openssl genpkey -algorithm Ed25519 -out worker-update-private.pem
openssl pkey -in worker-update-private.pem -pubout -outform DER | tail -c 32 | xxd -p -c 32
```

Commit the new Cargo version and lockfile, then push a matching `worker-vX.Y.Z` tag. The workflow tests the worker, builds the Windows executable with notices, and publishes it with its signed update manifest. Rerun the workflow to finish an interrupted draft. Publish a higher version to fix a published build. Builds without the configured public key can run locally. Existing released workers trust the public key embedded in their build.
