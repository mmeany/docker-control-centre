// Choosing the engine (M16): Settings shows what Automatic found, tests an
// address without saving, refuses a bad one, and saving switches engine
// straight away (open views start over). Off Windows, compose runs on this
// computer with no WSL choice.
module.exports = async (page, { shot }) => {
  await page.waitForSelector(".status-bar:has-text('ubuntu-dev · tcp://localhost:2375')");
  const go = async (address) => {
    await page.keyboard.press("Control+l");
    await page.fill(".address-input", address);
    await page.keyboard.press("Enter");
  };
  const openSettings = async () => {
    await page.click(".cmd-btn:has-text('Settings')");
    await page.waitForSelector(".dialog:has-text('Docker engine')");
  };
  const calls = (name) => page.evaluate((n) => window.__calls.filter((c) => c[0] === n).length, name);

  // A view with a stream, to see it start over after the switch.
  await go("/containers/@shop/shop-web-1/logs");
  await page.waitForSelector(".log-line:has-text('GET /health')");
  const logsBefore = await calls("stream_logs");

  // Automatic says what it found.
  await openSettings();
  await page.waitForSelector(".dialog .hint:has-text('Now using tcp://localhost:2375, found on this computer.')");
  await shot("automatic");

  // An address: tested without saving.
  await page.click(".dialog label:has-text('This address')");
  await page.fill(".settings-address", "unix:///var/run/docker.sock");
  await page.click(".btn:has-text('Test engine')");
  await page.waitForSelector(".ok-note:has-text('Docker 28.5.1 answered at unix:///var/run/docker.sock.')");
  await shot("address");
  if ((await calls("set_engine_address")) !== 0) throw new Error("Test shouldn't save");
  await page.fill(".settings-address", "tcp://localhost:1");
  await page.click(".btn:has-text('Test engine')");
  await page.waitForSelector(".warn-note:has-text(\"Can't reach the Docker engine at tcp://localhost:1\")");

  // Docker Desktop's pipe with compose in WSL: a warning.
  await page.fill(".settings-address", "npipe:////./pipe/docker_engine");
  await page.waitForSelector(".warn-note:has-text(\"The engine is Docker Desktop's\")");
  await page.click(".dialog label:has-text('On this computer (Docker Desktop)')");
  await page.waitForSelector(".warn-note:has-text(\"Docker Desktop's\")", { state: "detached" });
  await page.click(".dialog label:has-text('Inside WSL (')");

  // A bad address isn't saved; the dialog stays open.
  await page.fill(".settings-address", "localhost:2375");
  await page.click(".dialog-buttons .btn:has-text('Save')");
  await page.waitForSelector(".warn-note:has-text(\"isn't a tcp://, npipe:// or unix:// address\")");

  // Saving switches straight away: the status bar follows, the logs start over.
  await page.fill(".settings-address", "unix:///var/run/docker.sock");
  await page.click(".dialog-buttons .btn:has-text('Save')");
  await page.waitForSelector(".dialog:has-text('Docker engine')", { state: "detached" });
  await page.waitForSelector(".status-bar:has-text('ubuntu-dev · unix:///var/run/docker.sock')");
  await page.waitForSelector(".log-line:has-text('GET /health')");
  if ((await calls("stream_logs")) <= logsBefore) throw new Error("The logs didn't start over on the new engine");

  // Back to Automatic.
  await openSettings();
  await page.click(".dialog label:has-text('Automatic')");
  await page.click(".dialog-buttons .btn:has-text('Save')");
  await page.waitForSelector(".status-bar:has-text('ubuntu-dev · tcp://localhost:2375')");
  const saved = await page.evaluate(() => window.__calls.filter((c) => c[0] === "set_engine_address").map((c) => c[1].address));
  // The refused address reached Rust (which checks it) but wasn't kept.
  if (JSON.stringify(saved) !== JSON.stringify(["localhost:2375", "unix:///var/run/docker.sock", null])) throw new Error(`saved ${JSON.stringify(saved)}`);

  // Off Windows: compose runs on this computer; no WSL choice.
  await page.addInitScript(() => (window.__MOCK_OS__ = "linux"));
  await page.reload();
  await page.waitForSelector(".status-bar:has-text('tcp://localhost:2375')");
  await openSettings();
  await page.waitForSelector(".dialog .hint:has-text('On this computer, using the engine above.')");
  if (await page.$(".dialog label:has-text('Inside WSL')")) throw new Error("WSL offered off Windows");
  await shot("linux");
};
