(() => {
  const root = document.documentElement;
  const themeBtn = document.querySelector("[data-theme-toggle]");

  function applyTheme(theme) {
    root.dataset.theme = theme === "light" ? "light" : "dark";
    if (themeBtn) {
      const next = root.dataset.theme === "dark" ? "Terang" : "Gelap";
      themeBtn.setAttribute("aria-label", "Ganti ke tema " + next.toLowerCase());
      themeBtn.setAttribute("title", "Ganti ke tema " + next.toLowerCase());
    }
  }

  if (themeBtn) {
    applyTheme(root.dataset.theme || "dark");
    themeBtn.addEventListener("click", () => {
      const next = root.dataset.theme === "dark" ? "light" : "dark";
      applyTheme(next);
      try {
        localStorage.setItem("sp-theme", next);
      } catch (_) {}
    });
  }

  document.querySelectorAll("pre").forEach((pre) => {
    const wrap = document.createElement("div");
    wrap.className = "code";
    pre.parentNode.insertBefore(wrap, pre);

    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "copy-btn";
    btn.textContent = "Salin";
    btn.setAttribute("aria-label", "Salin kode");
    btn.addEventListener("click", async () => {
      const text = pre.innerText;
      try {
        await navigator.clipboard.writeText(text);
        btn.textContent = "Tersalin";
      } catch (_) {
        const range = document.createRange();
        range.selectNodeContents(pre);
        const sel = window.getSelection();
        sel.removeAllRanges();
        sel.addRange(range);
        btn.textContent = "Pilih teks";
      }
      setTimeout(() => {
        btn.textContent = "Salin";
      }, 1600);
    });
    wrap.appendChild(btn);
    wrap.appendChild(pre);
  });

  const tocLinks = [...document.querySelectorAll(".toc a[href^='#']")];
  if (tocLinks.length && "IntersectionObserver" in window) {
    const map = new Map();
    tocLinks.forEach((link) => {
      const target = document.getElementById(link.hash.slice(1));
      if (target) map.set(target, link);
    });
    const observer = new IntersectionObserver(
      (entries) => {
        entries.forEach((entry) => {
          if (!entry.isIntersecting) return;
          const active = map.get(entry.target);
          if (!active) return;
          tocLinks.forEach((link) => {
            link.classList.remove("active");
            link.removeAttribute("aria-current");
          });
          active.classList.add("active");
          active.setAttribute("aria-current", "true");
        });
      },
      { rootMargin: "-90px 0px -70% 0px", threshold: 0 }
    );
    map.forEach((_, target) => observer.observe(target));
  }
})();
