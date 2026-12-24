# The phone app on Google Play

Google Play takes an app bundle (`.aab`) and makes the APKs for each phone from it. The releases on GitHub stay as they
are: an APK, built by CI.

## The key

The bundle is signed with the same release key as the APK on GitHub ([release.md](release.md)). In Play Console, give Play
that key too (**Play app signing > Change key**) before the first upload. If Play signs with a key of its own, a phone
cannot go from the GitHub version to the Play version, or back, without uninstalling first.

## Building the bundle

Set these four variables, then build. Never put the values in a file of the repository.

| Variable | Value |
| --- | --- |
| `CROSSWIRE_KEYSTORE` | Full path of the keystore |
| `CROSSWIRE_KEYSTORE_PASSWORD` | Its password |
| `CROSSWIRE_KEY_ALIAS` | The key's alias |
| `CROSSWIRE_KEY_PASSWORD` | The key's password |

```powershell
.\scripts\build-android.ps1 -Play
```

- **Play takes each `versionCode` once.** Raise it in `android/app/build.gradle.kts` for every upload, also when the version's
  name stays the same.
- Automatic protection can stay off: the code is public, and the check it adds only makes the Play version differ from the
  one on GitHub.

## What Play is told

The store page, the Data safety form and the [privacy policy](../../site/privacy.html) must say the same, and the policy's
address is also in the phone app. When a change alters what the phone app sends, stores or asks of Google's libraries,
update all three.
