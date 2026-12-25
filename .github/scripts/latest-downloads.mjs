// Points the website's download buttons at the newest release that has both installers.
import { readFile, writeFile } from "node:fs/promises";

const base = "https://github.com/wuula/vibe-keeper/releases/download/";
const headers = process.env.GITHUB_TOKEN ? { authorization: `Bearer ${process.env.GITHUB_TOKEN}` } : {};
const response = await fetch("https://api.github.com/repos/wuula/vibe-keeper/releases?per_page=30", { headers });
if (!response.ok) throw new Error(`could not read releases: ${response.status}`);

const release = (await response.json())
  .filter((item) => !item.draft)
  .sort((a, b) => b.published_at.localeCompare(a.published_at))
  .map(({ tag_name, assets }) => ({
    tag: tag_name,
    urls: ["dmg", "exe"].map((type) => assets.find((asset) => asset.name.endsWith(`.${type}`))?.browser_download_url),
  }))
  .find(({ urls }) => urls.every((url) => url?.startsWith(base)));
if (!release) throw new Error("no release has both installers");

for (const file of ["site/index.html", "site/zh/index.html"]) {
  let page = await readFile(file, "utf8");
  for (const url of release.urls) {
    const type = url.split(".").at(-1);
    const link = new RegExp(`href="${base.replaceAll(".", "\\.")}[^"]+\\.${type}"`, "g");
    if (page.match(link)?.length !== 1) throw new Error(`${file}: expected one .${type} link`);
    page = page.replace(link, () => `href="${url}"`);
  }
  await writeFile(file, page);
}
console.log(`download buttons point to ${release.tag}`);
