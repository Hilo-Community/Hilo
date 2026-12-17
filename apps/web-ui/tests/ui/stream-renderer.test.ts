// @vitest-environment happy-dom
import { describe, expect, it, vi } from "vitest";
import { setCodeHighlighting } from "../../src/ui/code-blocks.js";
import { IncrementalMarkdownCache, renderChatMessage } from "../../src/ui/stream-renderer.js";

describe("renderChatMessage", () => {
  it("reserves the visible answer height through Markdown reflow until streaming ends", () => {
    const article = document.createElement("article");
    article.getBoundingClientRect = () =>
      new DOMRect(0, 0, 300, Math.max(240, Number.parseFloat(article.style.minHeight) || 0));
    renderChatMessage(article, "assistant", "long explanation", [], true);
    expect(article.style.minHeight).toBe("240px");
    renderChatMessage(article, "assistant", "", ["<ul><li>reformatted</li></ul>"], true);
    expect(article.style.minHeight).toBe("240px");
    renderChatMessage(article, "assistant", "", ["<ul><li>finished</li></ul>"], false);
    expect(article.style.minHeight).toBe("");
    expect(article.textContent).toBe("finished");
  });
  it("keeps the nodes of blocks that did not change, so a selection in them survives", () => {
    const article = document.createElement("article");
    renderChatMessage(article, "assistant", "", ["<p>one</p>", "<p>tw</p>"]);
    const first = article.querySelector("p");
    renderChatMessage(article, "assistant", "", ["<p>one</p>", "<p>two</p>", "<p>three</p>"]);
    expect(article.querySelector("p")).toBe(first);
    expect(article.innerHTML).toBe("<p>one</p>\n<p>two</p>\n<p>three</p>");
  });

  it("grows the same code card and highlights it once the stream ends", async () => {
    const article = document.createElement("article");
    const cache = new IncrementalMarkdownCache();
    const render = (text: string, streaming: boolean) =>
      renderChatMessage(article, "assistant", text, cache.update(text), streaming);

    setCodeHighlighting(true);
    try {
      render("```cpp\n", true);
      const card = article.querySelector(".hilo-code");
      expect(card).not.toBeNull();
      render("```cpp\nint", true);
      const text = card?.querySelector("code")?.firstChild;
      render("```cpp\nint n = 42;", true);
      expect(article.querySelector(".hilo-code")).toBe(card);
      expect(card?.querySelector("code")?.firstChild).toBe(text);
      expect(text?.textContent).toBe("int n = 42;");
      expect(card?.querySelector("code span")).toBeNull();

      render("```cpp\nint n = 42;\n``", true);
      render("```cpp\nint n = 42;\n```", false);
      expect(article.querySelector(".hilo-code")).toBe(card);
      await vi.waitFor(() => expect(card?.querySelector("code span")).not.toBeNull());
    } finally {
      setCodeHighlighting(false);
    }
  });

  it("replaces a changed block in place and drops removed ones", () => {
    const article = document.createElement("article");
    renderChatMessage(article, "assistant", "", ["<p>a</p>", "<p>b</p>", "<p>c</p>"]);
    const last = article.querySelectorAll("p")[2];
    renderChatMessage(article, "assistant", "", ["<p>a</p>", "<p>B</p>", "<p>c</p>"]);
    expect(article.innerHTML).toBe("<p>a</p>\n<p>B</p>\n<p>c</p>");
    expect(article.querySelectorAll("p")[2]).toBe(last);
    renderChatMessage(article, "assistant", "", ["<p>a</p>"]);
    expect(article.innerHTML).toBe("<p>a</p>");
  });

  it("starts over when something else wrote into the article", () => {
    const article = document.createElement("article");
    renderChatMessage(article, "assistant", "", ["<p>a</p>"]);
    renderChatMessage(article, "assistant", "plain", []);
    expect(article.textContent).toBe("plain");
    renderChatMessage(article, "assistant", "", ["<p>a</p>", "<p>b</p>"]);
    expect(article.innerHTML).toBe("<p>a</p>\n<p>b</p>");
  });
});
