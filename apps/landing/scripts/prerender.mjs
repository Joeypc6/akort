import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const rootDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const distDir = path.join(rootDir, "dist");
const ssrDir = path.join(rootDir, "dist-ssr");
const indexPath = path.join(distDir, "index.html");
const ssrEntry = path.join(ssrDir, "prerender.js");

const { render } = await import(pathToFileURL(ssrEntry).href);
const html = render();
const template = fs.readFileSync(indexPath, "utf8");

if (!template.includes("<!--app-html-->")) {
  throw new Error("Missing <!--app-html--> placeholder in dist/index.html");
}

const output = template.replace("<!--app-html-->", html);
fs.writeFileSync(indexPath, output, "utf8");
fs.rmSync(ssrDir, { recursive: true, force: true });
console.log("Prerendered dist/index.html");
