// @vitest-environment happy-dom
import { describe, expect, it } from "vitest";
import { renderChatMessage } from "./stream-renderer.js";

describe("renderChatMessage", () => {
  it("keeps the nodes of blocks that did not change, so a selection in them survives", () => {
    const article = document.createElement("article");
    renderChatMessage(article, "assistant", "", ["<p>one</p>", "<p>tw</p>"]);
    const first = article.querySelector("p");
    renderChatMessage(article, "assistant", "", ["<p>one</p>", "<p>two</p>", "<p>three</p>"]);
    expect(article.querySelector("p")).toBe(first);
    expect(article.innerHTML).toBe("<p>one</p>\n<p>two</p>\n<p>three</p>");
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
