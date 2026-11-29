import { describe, expect, it } from "vitest";
import { defaultConfig } from "../mock";
import { hintFor, missingBinary } from "./hints";

describe("error hints", () => {
  it("explains a missing UxPlay with a settings action", () => {
    const h = hintFor({ kind: "binaryNotFound", message: "required binary `uxplay` was not found on PATH or in the WinIOS bin directory" }, null);
    expect(h?.title).toBe("UxPlay is not installed");
    expect(h?.action?.target).toBe("settings");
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
