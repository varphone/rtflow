import { readFileSync, writeFileSync, renameSync, existsSync } from "node:fs";
import { fileURLToPath } from "node:url";
const dist = fileURLToPath(new URL("../../src/assets/dist/", import.meta.url));
const cssFile = dist + "assets/index.css";
if (existsSync(cssFile)) renameSync(cssFile, dist + "assets/app.css");
const html = readFileSync(dist + "index.html", "utf8")
  .replace(/(src|href)="\/assets\//g, "$1=\"__BASE__/assets/")
  .replace(/index\.css/g, "app.css");
writeFileSync(dist + "index.html", html);
console.log("dist/index.html base placeholder normalized");
