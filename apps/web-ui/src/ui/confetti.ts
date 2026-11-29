const PIECES = 90;
const COLORS = ["#e5484d", "#f5a524", "#46a758", "#3574d4", "#8e4ec6"];
const DURATION_MS = 2600;

/** A short shower of confetti over the window; nothing when motion is reduced. */
export function celebrate(doc: Document): void {
  if (doc.documentElement.dataset.reduceMotion === "true") return;
  if (doc.querySelector(".hilo-confetti")) return;
  const layer = doc.createElement("div");
  layer.className = "hilo-confetti";
  layer.setAttribute("aria-hidden", "true");
  for (let index = 0; index < PIECES; index++) {
    const piece = doc.createElement("i");
    piece.style.left = `${Math.random() * 100}%`;
    piece.style.background = COLORS[index % COLORS.length] ?? "";
    piece.style.animationDelay = `${Math.random() * 600}ms`;
    piece.style.animationDuration = `${1200 + Math.random() * 800}ms`;
    layer.append(piece);
  }
  doc.body.append(layer);
  doc.defaultView?.setTimeout(() => layer.remove(), DURATION_MS);
}
