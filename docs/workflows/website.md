# Changing the website

The website is one page, [`site/index.html`](../../site/index.html), and the privacy policy,
[`site/privacy.html`](../../site/privacy.html), with [`site/style.css`](../../site/style.css). It is published at
<https://kef-crosswire.com/> by [`pages.yml`](../../.github/workflows/pages.yml).

## Rules

- **No scripts, and nothing from other servers:** no fonts, counters, badges or embeds from elsewhere. The page's security
  policy blocks them, and the build fails if it finds one. The patch panel works with radio buttons and CSS.
- **It looks like the apps** ([ART.md](../ART.md)): same drawings, fonts and colours, orange for sending, steel blue for
  receiving. Pictures come from `assets/screenshots/`, so they follow that folder's rules about invented names.
- **It says what is true of the published version.** Describe a new feature when its release is out, not before.
- **Write the way a person would say it.** No marketing copy.
- **The privacy policy stays at `/privacy.html`.** Every phone app out there links to that address, and so does Google Play.
  When something changes what the apps send, store or ask of someone else's server, change the policy and its date too.

## Trying it

```powershell
python scripts/build-site.py $env:TEMP\crosswire-site
python -m http.server 8000 --directory $env:TEMP\crosswire-site     # http://localhost:8000
```

The script copies the page, adds the pictures, drawings and fonts it shares with the apps (the list is at its top; add a
new picture there), and fills in `{{version}}`, `{{exe_url}}` and the like from the newest release on GitHub.

Look at it dark and light, at about 360, 820 and 1360 px, with each of the four choices in the patch panel, and once
with the keyboard only.

## Publishing

A push to `master` that touches the page or its pictures publishes it. So does a new release, which updates the version
and the download buttons; there is nothing to do by hand.

The address is the custom domain in the repository's **Settings > Pages**, so there is no `CNAME` file. The build asks
GitHub for it and writes it into the page (the canonical address and the link preview). After changing the domain, run the
**Website** workflow by hand once DNS and HTTPS work.
