# Signing the installer

An unsigned installer makes Windows SmartScreen show "Windows protected your PC" and makes some antivirus programs
suspicious. The build is ready to sign with Microsoft's **Artifact Signing** (called Azure Trusted Signing until
2026). It stays unsigned until the account below exists and its details are set.

## What it costs and who can get it

Facts from Microsoft's pages, as read in December 2026:

- [I] Basic plan: 9.99 USD a month (several pages report this; check the Azure pricing page before signing up), 5,000 signatures, one certificate profile. A pay-as-you-go Azure subscription is
  needed; free, trial and sponsored subscriptions are not accepted.
- [V] Public-trust certificates are for organizations in the United States, Canada, the EU, the UK, Australia,
  New Zealand, Japan, South Korea, Singapore, Switzerland, Norway and Israel. **Individual developers must be in the
  United States or Canada**, with an Azure billing account of type "Individual" whose legal name and address match a
  government ID.
- [V] The certificates last three days. Every signature is timestamped, so it stays valid after that.
- [I] SmartScreen reputation still builds over time and downloads, but it builds on the publisher, not on each file.

Outside those countries, an OV code-signing certificate from a certificate authority is the alternative. The scripts
here only do Artifact Signing.

## One-time setup (the account owner does this)

1. In the Azure portal, create an **Artifact Signing account** in a region near you, and note its endpoint, for example
   `https://weu.codesigning.azure.net` (West Europe) or `https://eus.codesigning.azure.net` (East US). The endpoint must
   be in the account's region, or signing fails with 403.
2. Complete **identity validation** (Individual or Organization), then create a **certificate profile** (Public Trust).
3. Create an **app registration** (Microsoft Entra ID), give it a client secret, and give it the
   certificate profile signer role on the account ([I] *Artifact Signing Certificate Profile Signer*; it was called
   *Trusted Signing Certificate Profile Signer* before the rename).
4. On the build PC: install the Windows SDK (for `signtool.exe`, version 10.0.2261.755 or newer; not the 20348 SDK) and
   Microsoft's client tools: `winget install -e --id Microsoft.Azure.ArtifactSigningClientTools`. The client needs the
   .NET 8 runtime (x64).

## Building a signed installer

Set these environment variables, then run `.\scripts\build-installer.ps1` as usual:

| Variable | Value |
| --- | --- |
| `CROSSWIRE_SIGN_ENDPOINT` | the account's endpoint |
| `CROSSWIRE_SIGN_ACCOUNT` | the account name |
| `CROSSWIRE_SIGN_PROFILE` | the certificate profile name |
| `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET` | the app registration ([I] read by the client's Azure sign-in, `EnvironmentCredential`) |

Optional: `CROSSWIRE_SIGNTOOL` (path to `signtool.exe`) and `CROSSWIRE_SIGN_DLIB` (path to the x64
`Azure.CodeSigning.Dlib.dll`) if the scripts don't find them.

What happens:

- `scripts/build-installer.ps1` signs `crosswire_vcam.dll` before it is packed, and gives Tauri
  `scripts/sign-file.ps1` as its sign command. Tauri then signs the app, the uninstaller and the installer.
- `scripts/sign-file.ps1` runs `signtool sign /fd SHA256 /tr http://timestamp.acs.microsoft.com /td SHA256` with
  Microsoft's dlib and a `metadata.json` it writes to `target\signing\`. Nothing secret is written there.
- A file that already has a valid signature is left as it is. VB-Audio's VB-CABLE package must stay exactly as
  VB-Audio ships it.

Without the variables, the build prints "Not signing" and makes an unsigned installer, as before.

## Releases from GitHub

The release workflow runs `scripts/build-installer.ps1`, so it signs once the variables are there. To sign releases,
add the six values as repository secrets and pass them as `env:` to that step in `.github/workflows/release.yml`.
That edit is left for the account owner, on purpose: the workflow should change only together with the secrets.

Sources: [Artifact Signing quickstart](https://learn.microsoft.com/en-us/azure/artifact-signing/quickstart),
[SignTool integration](https://learn.microsoft.com/en-us/azure/artifact-signing/how-to-signing-integrations),
[Tauri: Windows code signing](https://v2.tauri.app/distribute/sign/windows/).
