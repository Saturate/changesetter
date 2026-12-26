const fs = require("fs");
const path = require("path");

function packageVersion(dir) {
  const { version } = JSON.parse(fs.readFileSync(path.join(dir, "package.json"), "utf8"));
  const parts = /^(\d+)\.(\d+)\.(\d+)$/.exec(version);
  if (!parts) throw new Error(`${dir}: Azure DevOps takes only x.y.z versions, not ${version}`);
  return { version, Major: parts[1], Minor: parts[2], Patch: parts[3] };
}

function writeVersions(root, tasks) {
  const extension = path.join(root, "vss-extension.json");
  const { version } = packageVersion(root);
  fs.writeFileSync(extension, fs.readFileSync(extension, "utf8").replace(/"version": "[^"]*"/, `"version": "${version}"`));

  for (const task of tasks) {
    const dir = path.join(root, "tasks", task);
    const manifest = path.join(dir, "task.json");
    const parts = packageVersion(dir);
    fs.writeFileSync(manifest, fs.readFileSync(manifest, "utf8").replace(/"(Major|Minor|Patch)": \d+/g, (_, key) => `"${key}": ${parts[key]}`));
  }
}

module.exports = { writeVersions };
