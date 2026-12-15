const {writeFileSync} = require("node:fs");
const {join} = require("node:path");
const assert = require("node:assert/strict");
const {chromium} = require("playwright");

(async () => {
  const browser = await chromium.launch();
  const page = await browser.newPage({viewport:{width:390,height:850}});
  const pageErrors = [];
  page.on("pageerror", error => pageErrors.push(error.message));
  async function openLogin(url) {
    await page.goto(url);
    assert.deepEqual(pageErrors, [], "Dashboard threw during startup");
    await page.locator("#email").waitFor({state:"visible", timeout:5000});
  }
  try {
    const mode = process.argv[2];
    if (mode === "reuse") {
      const context = await browser.newContext({javaScriptEnabled:false});
      const connector = await context.newPage();
      await connector.goto("http://127.0.0.1:3211/");
      await connector.waitForURL("http://127.0.0.1:3210/", {timeout:10000});
      assert.equal(await connector.title(), "BUD");
      await context.close();
      return;
    }
    if (mode === "connect") {
      await page.goto("http://127.0.0.1:3211/");
      await page.locator("#spinner").waitFor({state:"visible"});
      writeFileSync(join(process.env.BUD_FIXTURE_ROOT, "browser-ready"), "");
      await page.waitForURL("http://127.0.0.1:3210/", {timeout:15000});
      assert.equal(await page.title(), "BUD");
      return;
    }
    if (mode === "runtime-tags") {
      const {BUD_FIXTURE_URL, BUD_FIXTURE_PROJECT, BUD_FIXTURE_ATTACHMENT} = process.env;
      await page.setViewportSize({width:1280, height:850});
      await openLogin(BUD_FIXTURE_URL);
      await page.locator("#email").fill("fixture@example.test");
      await page.locator("#password").fill("fixture-bud-password");
      await page.getByRole("button", {name:"Sign in"}).click();
      await page.locator("#run-options > summary").click();
      await page.locator("#project").fill(BUD_FIXTURE_PROJECT);
      await page.getByRole("button", {name:"Browse VPS"}).click();
      await page.getByRole("button", {name:"Use this folder"}).click();
      const prompt = page.locator("#prompt");
      await prompt.fill("Review $");
      await page.getByRole("option", {name:"fixture-home", exact:true}).click();
      assert.equal(await prompt.inputValue(), "Review $fixture-home ");
      await prompt.fill("Review $fixture-home @");
      await page.getByRole("option", {name:"AGENTS.md", exact:true}).waitFor();
      await page.getByRole("option", {name:"Browse approved root"}).click();
      await page.getByRole("option", {name:"other/", exact:true}).click();
      await page.getByRole("option", {name:"notes file.txt", exact:true}).click();
      assert.equal(await prompt.inputValue(), "Review $fixture-home @" + JSON.stringify(BUD_FIXTURE_ATTACHMENT) + " ");
      return;
    }
    const fetched = [];
    page.on("request", request => fetched.push(request.url()));
    await openLogin("http://127.0.0.1:3210/");
    assert.equal((await page.request.get("http://127.0.0.1:3210/api/inbox")).status(), 401);
    await page.locator("#email").fill("owner@example.test");
    await page.locator("#password").fill("browser-fixture-password");
    await page.getByRole("button",{name:"Sign in"}).click();
    await page.getByText("How can I help you today?").waitFor();
    await page.locator("#sidebar-toggle").click();
    await page.getByRole("button", {name:"Inbox", exact:true}).click();
    const inbox = page.getByRole("dialog", {name:"Inbox", exact:true});
    await inbox.waitFor();
    await inbox.getByRole("button", {name:"Close", exact:true}).click();
    await page.locator("#sidebar-toggle").click();
    assert.equal(fetched.some(url => url.includes("/vendor/xterm")), false);
    await page.locator("#pick-model").click();
    await page.locator("#model option[value=fixture]").waitFor({state:"attached"});
    await page.locator("#model").selectOption("fixture");
    await page.getByText("Project & attachments").click();
    await page.locator("#project").fill(process.env.BUD_FIXTURE_PROJECT);
    await page.getByRole("button",{name:"Browse VPS"}).click();
    await page.getByRole("button",{name:"Use this folder"}).click();
    await page.getByRole("button",{name:"Launch sub-agent"}).click();
    await page.locator("#launch-name").fill("Fixture reviewer");
    await page.locator("#launch-task").fill("Suggest an extra file to inspect");
    await page.getByRole("button",{name:"Add to next run"}).click();
    await page.locator("#prompt").fill("Inspect this fixture project");
    await page.locator("#send").click();
    await page.getByRole("button",{name:"Approve",exact:true}).click();
    await page.getByText("Waiting for the model’s next step.",{exact:true}).waitFor();
    assert.equal(await page.locator("#run-working .spinner").isVisible(), true);
    await page.locator("#session-actions").click();
    assert.equal(await page.locator("#session-delete").isDisabled(), true);
    await page.locator("#session-name").fill("Named fixture session");
    await page.getByRole("button", {name:"Rename session", exact:true}).click();
    await page.getByRole("heading", {name:"Named fixture session", exact:true}).waitFor();
    await page.locator("#prompt").fill("Please read the fixture first.");
    await page.getByRole("button",{name:"Interrupt and send follow-up"}).click();
    await page.locator(".streaming").getByText("Reading the selected project file.").waitFor();
    writeFileSync(join(process.env.BUD_FIXTURE_ROOT, "saw-stream"), "");
    await page.getByText("Read second.txt", {exact:true}).waitFor();
    await page.getByText("Fixture reviewer · Check the second fixture.",{exact:true}).waitFor();
    await page.getByText("Read fixture.txt",{exact:true}).first().waitFor();
    await page.getByText("The project file was inspected.",{exact:true}).waitFor();
    const url = page.url();
    await page.locator("#prompt").fill("Confirm after completion");
    await page.locator("#send").click();
    await page.getByText("Follow-up completed.",{exact:true}).waitFor();
    assert.equal(page.url(),url);
    await page.locator("#sidebar-toggle").click();
    await page.getByRole("button", {name:"Session actions for Named fixture session", exact:true}).click();
    assert.equal(await page.locator("#session-name").inputValue(), "Named fixture session");
    page.once("dialog", dialog => dialog.accept());
    await page.locator("#session-delete").click();
    await page.getByRole("heading", {name:"How can I help you today?"}).waitFor();
    const deleted = await page.request.get(new URL("/api/runs/" + new URL(url).searchParams.get("run"), url).href);
    assert.equal(deleted.status(), 404);
    const saved = await page.evaluate(() => api("settings"));
    assert.equal(saved.provider, "fixture");
    assert.equal(saved.model, "fixture");
    assert(saved.providers.some(provider => provider.id === "openrouter"));
    assert(saved.providers.some(provider => provider.id === "nvidia"));
    const custom = await page.evaluate(() => api("providers", {name:"Fixture custom", base:"https://example.test/v1",api_key:"fixture-provider-key", effort_format:"standard"}));
    const refreshed = await page.evaluate(() => api("settings"));
    assert.equal(refreshed.providers.find(provider => provider.id === custom.id).has_key,true);
    await page.goto("http://127.0.0.1:3210/");
    await page.getByRole("button",{name:"fixture",exact:true}).waitFor();
    const policy = await page.evaluate(() => api("project-policy", {auto_approve:true}));
    assert.equal(policy.auto_approve,true);
    assert.equal(await page.evaluate(async () => (await api("project-policy")).auto_approve),true);
    const run = await page.evaluate(project => api("runs", {
      provider:"fixture", model:"fixture", prompt:"Automatic project fixture", project, room:""
    }), process.env.BUD_FIXTURE_PROJECT);
    await page.goto("http://127.0.0.1:3210/?run=" + run.id);
    await page.getByText("The project file was inspected.",{exact:true}).waitFor();
    const codex = await page.evaluate(project => api("runs", {
      provider:"fixture", model:"fixture", prompt:"Run the isolated Codex fixture",
      project, agent:"codex_cli"
    }), process.env.BUD_FIXTURE_PROJECT);
    await page.goto("http://127.0.0.1:3210/?run=" + codex.id);
    await page.getByText("Verification passed.", {exact:true}).waitFor();
    await page.getByText("Codex fixture finished.", {exact:true}).last().waitFor();
    await page.goto("http://127.0.0.1:3210/");
    await page.locator("#recent-workspaces").selectOption(process.env.BUD_FIXTURE_PROJECT);
    assert.equal(await page.locator("#project").inputValue(), process.env.BUD_FIXTURE_PROJECT);
  } catch (error) {
    if (pageErrors.length) console.error("Page errors:", pageErrors.join("\n"));
    console.error(await page.locator("body").innerText({timeout:3000}).catch(() => ""));
    throw error;
  } finally {
    await browser.close();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
