---
name: gist-media
description: Host new repository images and demo videos in GitHub Gist instead of committing binary blobs to git, with commit-pinned raw URLs and a mandatory backlink README.md inside the Gist for safe future cleanup.
---

# Hosting Repository Images & Videos via GitHub Gist

Use this skill whenever adding or updating showcase screenshots, diagrams, or demo animations referenced in `README.md`, `README.zh-CN.md`, `docs/site/`, or other repo docs.

## Policy

- **Never commit new binary media to git:** Do not add new PNG, WebP, GIF, or MP4 blobs under `docs/assets/` (keep existing historical files only when untouched).
- **Host in GitHub Gist with commit-pinned URLs:** Always embed `https://gist.githubusercontent.com/<owner>/<gist-id>/raw/<COMMIT_SHA>/<filename>` so links never drift on later Gist updates.
- **Synthetic data only:** Zero real API keys, tokens, emails, usernames, private repo/project names, or local user paths.

## Format Rules

| Use Case | Format | Why |
| --- | --- | --- |
| Static screenshot | `.png` | Gist serves `content-type: image/png` with HTTP 200. |
| Animated demo / walkthrough | Animated `.webp` (`img2webp`) | Gist serves `content-type: image/webp` with crisp text and small size; works in both GitHub Markdown and HTML `<img>`. |
| Video (`<video src="...mp4">`) | **Do NOT use Gist `.mp4`** | `gist.githubusercontent.com` serves `.mp4` as `application/octet-stream` with `x-content-type-options: nosniff`, so browsers refuse to play it inline in `<video>`. Convert to animated `.webp` instead. |

## Mandatory Gist `README.md` Backlink Manifest

Every asset Gist **must** include a `README.md` that links back to where each file is used so unused Gists can be safely deleted later:

```markdown
# <Topic> Media Assets

Hosted media assets for [Jacksunwei/agy-companion](https://github.com/Jacksunwei/agy-companion) (synthetic data only).

## Where Each Asset Is Used

| File | Type | Used In |
| --- | --- | --- |
| `demo.webp` | Animated WebP | [`README.md`](https://github.com/Jacksunwei/agy-companion/blob/main/README.md), [`docs/site/index.html`](https://github.com/Jacksunwei/agy-companion/blob/main/docs/site/index.html) |
| `usage.png` | PNG | [`docs/site/guides/usage-and-cost-tracking.html`](https://github.com/Jacksunwei/agy-companion/blob/main/docs/site/guides/usage-and-cost-tracking.html) |

## Safe Cleanup

Before deleting this Gist, confirm zero remaining references in the repo:

```bash
rg <gist-id>
# Once empty:
gh gist delete <gist-id>
```
```

## Workflow

1. **Reuse or create a Gist:**
   - Reuse the canonical showcase Gist (`5e0ef92a5aebfdec922aaa49573536eb`) for README/site media, or create a dedicated unlisted Gist for one-off assets/PRs:
     ```bash
     GIST_URL=$(gh gist create README.md --desc "agy-companion media assets" | tail -n1)
     ```
2. **Clone, copy assets, update `README.md`, and push:**
   ```bash
   GIST_DIR=$(mktemp -d /tmp/agy-gist-XXXXXX)
   git clone "https://gist.github.com/<gist-id>.git" "$GIST_DIR"
   cp /path/to/asset.webp "$GIST_DIR/"
   # Update "$GIST_DIR/README.md" with backlinks to every repo file/PR using the asset
   cd "$GIST_DIR"
   git add -A
   git commit -m "chore(assets): add <asset> and update backlink table"
   git push origin HEAD
   SHA=$(git rev-parse HEAD)
   echo "Pinned URL: https://gist.githubusercontent.com/<owner>/<gist-id>/raw/${SHA}/<asset>"
   rm -rf "$GIST_DIR"
   ```
3. **Verify HTTP `200` and `content-type` before opening the PR:**
   ```bash
   curl -sI "https://gist.githubusercontent.com/<owner>/<gist-id>/raw/${SHA}/<asset>" | grep -iE "^HTTP/|^content-type:"
   ```
   Expect `HTTP/2 200` and `image/webp` or `image/png`.
4. **Update repo references:** Point Markdown/HTML links to the new commit-pinned URL and confirm `git diff --stat origin/main..HEAD` shows zero binary files added/modified in git.

## Safe Cleanup Later

When retiring a Gist or individual asset:
1. Remove the references from repo docs/HTML and merge.
2. Run `rg <gist-id>` on `main` to confirm zero remaining references.
3. Delete the unused file from the Gist (and update its `README.md`), or run `gh gist delete <gist-id>` when no files remain in use.
