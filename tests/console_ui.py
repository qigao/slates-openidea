"""Browser smoke check for the sandboxed Slate Build console (requires Playwright)."""

import os
import sys
from pathlib import Path

from playwright.sync_api import sync_playwright


ROOT = Path(__file__).resolve().parents[1]
html = (ROOT / "web/console.html").read_text(encoding="utf-8")
bridge = """<script>
window.messages = [];
window.savedFiles = [];
window.openidea = {
  postMessage(text) { messages.push(JSON.parse(text)); },
  onMessage(callback) { window.receive = data => callback(JSON.stringify(data)); },
  async saveFile(opts) { savedFiles.push(opts); return "C:/workspace/.openidea/run.toml"; }
};
</script>"""
injected = html.replace("<head>", "<head>" + bridge, 1)

themes = {
    "dark": {
        "bg": "rgb(25, 26, 28)", "fg": "rgb(209, 211, 217)", "fg-strong": "rgb(223, 225, 229)",
        "fg-muted": "rgb(140, 143, 149)", "bg-hover": "rgb(46, 47, 48)", "bg-input": "rgb(25, 26, 28)",
        "focus-ring": "rgb(56, 113, 225)", "accent": "rgb(56, 113, 225)", "link": "rgb(113, 161, 254)",
        "success": "rgb(109, 176, 131)", "danger": "rgb(245, 126, 132)", "info": "rgb(84, 138, 247)",
        "border": "rgb(38, 40, 44)",
    },
    "light": {
        "bg": "rgb(255, 255, 255)", "fg": "rgb(0, 0, 0)", "fg-strong": "rgb(0, 0, 0)",
        "fg-muted": "rgb(108, 112, 126)", "bg-hover": "rgb(237, 237, 237)", "bg-input": "rgb(255, 255, 255)",
        "focus-ring": "rgb(56, 113, 225)", "accent": "rgb(56, 113, 225)", "link": "rgb(47, 94, 185)",
        "success": "rgb(51, 133, 85)", "danger": "rgb(197, 78, 88)", "info": "rgb(56, 113, 225)",
        "border": "rgb(233, 234, 238)",
    },
}


with sync_playwright() as playwright:
    channel = os.environ.get("SLATE_TEST_BROWSER_CHANNEL", "msedge" if sys.platform == "win32" else None)
    browser = playwright.chromium.launch(channel=channel, headless=True)
    page = browser.new_page(viewport={"width": 720, "height": 340})
    errors, requests = [], []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.on("request", lambda request: requests.append(request.url))
    page.set_content(injected)

    assert page.evaluate("messages[0]") == {"action": "ready"}
    run = {
        "id": 1,
        "workspace": "C:/workspace",
        "action": "test",
        "label": "Test · turbo_media_test_pipeline",
        "target": "turbo_media_test_pipeline",
        "project": "C:/workspace/app",
        "program": "slate",
        "args": ["test", "--root", "C:/workspace/app", "--target", "turbo_media_test_pipeline"],
    }
    page.evaluate("data => receive(data)", {"op": "start", "run": run})
    msgs = page.evaluate("messages")
    assert {"action": "poll", "id": 1} in msgs, msgs

    # Feed real piped slate (SLATE_CONSOLE=1 ANSI) + plain piped tinytest output + CR overwrite + file:line.
    chunks = [
        ("[1/2] compiling pipeline.c\r[2/2] linking turbo_media_test_pipeline.exe\n", "", None),
        ("\x1b[1;36m[Slate]\x1b[0m Test turbo_media_test_pipeline\n\x1b[36mRUN  \x1b[mturbo_media_test_pipeline\n", "", None),
        ("  test_roundtrip\n  [ OK    ] (0.15ms)\n  test_generate_ice_credentials\n  [ OK    ] (0.91ms)\n\n", "", None),
        ("==All Tests Summary==\nTotal tests [PASSED]:\t15\nTotal tests [FAILED]:\t0\nAssertions: 101 passed, 0 failed\nAll tests passed in 0.006056 sec.\n\x1b[32mPASS \x1b[mturbo_media_test_pipeline\nCheck note at app/src/main.c:42:7\n", "", 0),
    ]
    for out, err, status in chunks:
        page.evaluate("data => receive(data)", {"op": "chunk", "id": 1, "stdout": out, "stderr": err, "status": status})
    page.wait_for_timeout(50)

    assert page.locator("#status").inner_text() == "Passed"
    assert page.locator("#stop").is_disabled()
    assert page.locator("#stdin-form").is_hidden()
    assert page.locator("#test-bar").is_visible()
    assert "Tests passed: 15 of 15" in page.locator("#test-summary").inner_text()

    lines = [el.inner_text() for el in page.locator("#output .line").all()]
    assert any("[2/2] linking turbo_media_test_pipeline.exe" in l and "[1/2]" not in l for l in lines), lines
    assert any("[ OK    ] (0.15ms)" in l for l in lines), lines
    assert any(l.strip() == "==All Tests Summary==" for l in lines), lines
    assert any("All tests passed in 0.006056 sec." in l for l in lines), lines
    assert any("Process finished with exit code 0" in l for l in lines), lines

    # Inline Find bar (OpenIDEA ConsoleFindBar)
    page.locator("#find").click()
    assert page.locator("#find-bar").is_visible()
    page.locator("#find-input").fill("OK")
    assert page.locator("#find-count").inner_text() == "1/2"
    page.locator("#find-next").click()
    assert page.locator("#find-count").inner_text() == "2/2"
    page.locator("#find-close").click()
    assert page.locator("#find-bar").is_hidden()

    page.locator("button.loc").click()
    assert page.evaluate("messages.at(-1)") == {"action": "open", "path": "app/src/main.c", "line": 42, "column": 7}

    output_dir = ROOT / ".dev/console-ui"
    output_dir.mkdir(parents=True, exist_ok=True)
    for name, variables in themes.items():
        page.evaluate("""({ name, variables }) => {
          document.documentElement.dataset.theme = name;
          document.documentElement.style.colorScheme = name;
          for (const [k, v] of Object.entries(variables))
            document.documentElement.style.setProperty('--openidea-' + k, v);
        }""", dict(name=name, variables=variables))
        assert page.evaluate("getComputedStyle(document.body).backgroundColor") == variables["bg"]
        ok_color = page.locator("#output span", has_text="[ OK    ]").first.evaluate("e => getComputedStyle(e).color")
        passed_color = page.locator("#output span", has_text="[PASSED]").first.evaluate("e => getComputedStyle(e).color")
        assert ok_color != variables["fg"], (name, ok_color)
        assert passed_color == ok_color, (name, passed_color, ok_color)
        page.screenshot(path=str(output_dir / f"{name}.png"))

    # Rerun notifies plugin backend
    page.locator("#rerun").click()
    assert page.evaluate("messages.at(-1)") == {"action": "rerun"}

    # Export .openidea/run.toml banner + saveFile flow
    sample_toml = '[[configurations]]\nid = "slate-debug-app"\nkind = "native"\ndebug-adapter = "lldb-dap"\n'
    page.evaluate(
        "data => receive(data)",
        {"op": "export_run_toml", "toml": sample_toml, "count": 2, "path": "C:/workspace/.openidea/run.toml"},
    )
    assert page.locator("#export-bar").is_visible()
    assert page.locator("#status").inner_text() == "Exported"
    page.locator("#export-save").click()
    page.wait_for_timeout(30)
    saved = page.evaluate("savedFiles")
    assert len(saved) == 1 and saved[0]["name"] == "run.toml" and "lldb-dap" in saved[0]["data"], saved

    assert errors == [], errors
    assert requests == [], requests
    browser.close()

print("Slate Build piped console ANSI, tinytest highlighting, themes, links and lifecycle passed.")
