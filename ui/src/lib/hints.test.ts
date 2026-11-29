import { describe, expect, it } from "vitest";
import { defaultConfig } from "../mock";
import { hintFor, missingBinary } from "./hints";

describe("error hints", () => {
  it("offers USB mirroring when UxPlay is missing", () => {
    const h = hintFor({ kind: "binaryNotFound", message: "required binary `uxplay` was not found on PATH or in the WinIOS bin directory" }, null);
    expect(h?.title).toBe("UxPlay is not installed");
    expect(h?.action).toEqual({ label: "Use USB mirroring", target: "useUsbMirror" });
  });

  it("turns USB screenshot failures into a settings hint", () => {
    const h = hintFor(
      { kind: "mirror", message: "video capture failed: USB screenshots need the developer disk image, and iOS 17.5 uses a personalized one that can't be mounted from Windows yet. Switch Mirror backend to \"UxPlay (AirPlay)\" or \"WDA screenshots\" in Settings." },
      null,
    );
    expect(h?.title).toBe("USB mirroring can't start");
    expect(h?.message.startsWith("USB screenshots need")).toBe(true);
    expect(h?.action?.target).toBe("settings");
    expect(hintFor({ kind: "mirror", message: "video capture failed: USB screenshot failed: boom" }, null)).toBeNull();
  });

  it("sends other missing tools to Doctor", () => {
    const h = hintFor({ kind: "binaryNotFound", message: "required binary `ideviceinstaller` was not found" }, null);
    expect(h?.title).toBe("ideviceinstaller is not installed");
    expect(h?.action?.target).toBe("doctor");
    expect(missingBinary("no backticks")).toBeNull();
  });

  it("explains an unreachable WebDriverAgent using the configured URL", () => {
    const cfg = defaultConfig();
    cfg.mirror.wdaUrl = "http://127.0.0.1:9100";
    const h = hintFor({ kind: "wda", message: "WebDriverAgent request failed: POST /session: error sending request for url (http://127.0.0.1:9100/session)" }, cfg);
    expect(h?.title).toBe("WebDriverAgent isn't running");
    expect(h?.message).toContain("http://127.0.0.1:9100");
  });

  it("leaves other errors alone", () => {
    expect(hintFor({ kind: "wda", message: "WebDriverAgent request failed: 500 session crashed" }, null)).toBeNull();
    expect(hintFor({ kind: "io", message: "disk full" }, null)).toBeNull();
  });
});

import { stripXcodeContainer } from "../components/dialogs";

describe("project directory", () => {
  it("strips a selected .xcodeproj / .xcworkspace", () => {
    expect(stripXcodeContainer("C:\\Users\\me\\driveapp\\ios\\Runner.xcodeproj")).toBe("C:\\Users\\me\\driveapp\\ios");
    expect(stripXcodeContainer("/a/App.xcworkspace/")).toBe("/a");
    expect(stripXcodeContainer("C:\\Users\\me\\driveapp")).toBe("C:\\Users\\me\\driveapp");
  });
});

import { wizardSteps } from "../components/setup-wizard";
import type { GuidedStatus } from "../types";

describe("guided setup steps", () => {
  const base: GuidedStatus = {
    containerExists: true,
    consolePublished: true,
    vmPhase: "booting",
    ssh: "unreachable",
    keyConfigured: false,
    vncViewer: null,
    vncAddress: "localhost:5999",
    sshUser: "user",
    iphones: [],
    warnings: [],
    remote: false,
    remoteAddress: null,
    cloudflareTunnel: false,
  };

  it("remote Mac: address first, then the install on the server, then connect", () => {
    const remote = { ...base, remote: true, containerExists: false, consolePublished: null, vmPhase: "notInstalled" as const, ssh: null };
    expect(wizardSteps(remote, null).slice(0, 3)).toEqual(["active", "waiting", "waiting"]);
    const addressed = { ...remote, remoteAddress: "mac.example.net:22022", vmPhase: "stopped" as const, ssh: "unreachable" as const };
    expect(wizardSteps(addressed, null).slice(0, 3)).toEqual(["done", "active", "waiting"]);
    expect(wizardSteps({ ...addressed, ssh: "needsKey" }, null).slice(0, 3)).toEqual(["done", "done", "active"]);
  });

  it("asks to recreate a VM without console first", () => {
    expect(wizardSteps({ ...base, consolePublished: false }, null).slice(0, 3)).toEqual(["active", "waiting", "waiting"]);
  });

  it("moves from install to connect to tools", () => {
    expect(wizardSteps(base, null).slice(0, 3)).toEqual(["done", "active", "waiting"]);
    expect(wizardSteps({ ...base, ssh: "needsKey" }, null).slice(0, 4)).toEqual(["done", "done", "active", "waiting"]);
    const ready = { ...base, ssh: "ready" as const, keyConfigured: true, vmPhase: "running" as const };
    expect(wizardSteps(ready, null)[3]).toBe("active");
    expect(wizardSteps(ready, { steps: [{ id: "a", title: "A", outcome: { state: "installed" } }] })[3]).toBe("done");
    expect(wizardSteps(ready, { steps: [{ id: "a", title: "A", outcome: { state: "failed", detail: "x" } }] })[3]).toBe("error");
  });

  it("tracks the iPhone", () => {
    const dev = { busid: "1-9", vid: "05ac", pid: "12a8", description: "iPhone", state: "notShared" as const };
    expect(wizardSteps({ ...base, iphones: [dev] }, null)[4]).toBe("active");
    expect(wizardSteps({ ...base, iphones: [{ ...dev, state: "attached" }] }, null)[4]).toBe("done");
  });
});

it("routes the macOS-not-ready build error to guided setup", async () => {
  const { hintFor } = await import("./hints");
  const h = hintFor({ kind: "build", message: "build failed at stage syncingSources: cannot reach macOS over SSH (…)" }, null);
  expect(h?.action?.target).toBe("setup");
});
