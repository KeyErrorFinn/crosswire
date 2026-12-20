# Fixing or polishing a screen

1. **Reproduce it** at a narrow width (about 420 px for the PC app, 360 px for the phone page) and a wide one.
2. **Find the file.** PC: `ui/index.html`, `ui/app.js`, `ui/style.css`. Phone: `phone-web/`. There is no build step.
3. **Use what is there.** Colours, spacing and radii are variables at the top of each stylesheet. Orange is sending,
   steel blue is receiving, amber is the main action. No neon glows, glass effects, emoji icons or tracked capitals
   ([DOS-AND-DONTS](../DOS-AND-DONTS.md), [ART.md](../ART.md)).
4. **Show what is missing** (no camera, no cable, no second PC) instead of leaving a blank or a spinner.
5. **Check dark and light** on the PC app (the theme follows Windows).
6. **Screenshots** with invented names and addresses go in the pull request, and in `assets/screenshots/` if the README
   should show them (add their provenance to `assets/screenshots/README.md`).
7. A line under **Unreleased** in `CHANGELOG.md`.
