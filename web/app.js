(() => {
  const ARCH_NODES = {
    dns: {
      title: "Wildcard *.test DNS",
      summary: "Embedded DNS responder resolves every local project under *.test without manual /etc/hosts edits.",
      specs: [
        ["Resolver", "127.0.0.1:53535"],
        ["Domains", "https://<project>.test"],
        ["Hosts sync", "Automatic per project"],
        ["Control", "Settings & Doctor checks"]
      ]
    },
    proxy: {
      title: "Caddy, Apache & Nginx",
      summary: "Caddy owns local HTTPS and *.test routing, proxying each project to either Apache httpd or Nginx and its PHP-FPM socket.",
      specs: [
        ["Ports", "80, 443, 2019"],
        ["Web servers", "Caddy, Apache, Nginx"],
        ["CA trust", "OS Keychain + Firefox NSS"],
        ["TLS", "Zero-warning local HTTPS"]
      ]
    },
    daemon: {
      title: "phloxd Supervisor",
      summary: "Background daemon supervising isolated PHP-FPM, Apache, Nginx, Caddy, and global Mailpit, Valkey, and Memcached services with crash recovery and live RSS memory reporting.",
      specs: [
        ["Process", "phloxd (native OS)"],
        ["Control", "Local IPC socket"],
        ["Telemetry", "Live app & project RSS"],
        ["Logs", "~/.phlox/logs/services/"]
      ]
    },
    php: {
      title: "Isolated PHP-FPM",
      summary: "Each project pins any PHP version from 5.x to 8.x and Composer 1.x or 2.x, imports local archives or binaries, or uses a custom PHP build URL with shared php.ini editing.",
      specs: [
        ["Versions", "PHP 5.x to 8.x (legacy ready)"],
        ["Composer", "Multi-version 1.x & 2.x"],
        ["Config", "Shared php.ini editor"],
        ["Runtime", "Native OS binary"]
      ]
    },
    db: {
      title: "Databases & Services",
      summary: "Per-project SQLite, MySQL, MariaDB, and PostgreSQL alongside toggleable Mailpit email catching, Valkey, and Memcached services.",
      specs: [
        ["Databases", "SQLite, MySQL, MariaDB, PG"],
        ["Services", "Mailpit, Valkey, Memcached"],
        ["Ports", "Configurable per service"],
        ["Web UI", "phpMyAdmin, Adminer, Mailpit"]
      ]
    },
    shim: {
      title: "Project-Aware CLI Shims",
      summary: "Run php, composer, valkey-cli, or redis-cli from any terminal directory and phlox-shim automatically resolves the active project or service runtime.",
      specs: [
        ["Binary", "phlox-shim"],
        ["PATH", "~/.phlox/bin"],
        ["Shims", "php, composer, valkey-cli"],
        ["Resolution", "Directory-aware lookup"]
      ]
    }
  };

  const nodeButtons = Array.from(document.querySelectorAll("[data-node]"));
  const titleEl = document.getElementById("inspector-title");
  const summaryEl = document.getElementById("inspector-summary");
  const specsEl = document.getElementById("inspector-specs");

  function renderNode(key) {
    const data = ARCH_NODES[key];
    if (!data || !titleEl || !summaryEl || !specsEl) return;

    titleEl.textContent = data.title;
    summaryEl.textContent = data.summary;
    specsEl.innerHTML = "";

    for (const [label, value] of data.specs) {
      const row = document.createElement("div");
      row.className = "spec-item";

      const dt = document.createElement("dt");
      dt.textContent = label;

      const dd = document.createElement("dd");
      dd.className = "measured";
      dd.textContent = value;

      row.append(dt, dd);
      specsEl.append(row);
    }

    for (const btn of nodeButtons) {
      const active = btn.dataset.node === key;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    }
  }

  for (const btn of nodeButtons) {
    btn.addEventListener("click", () => renderNode(btn.dataset.node));
  }

  const tabs = Array.from(document.querySelectorAll('[role="tab"]'));
  const panels = Array.from(document.querySelectorAll('[role="tabpanel"]'));

  function selectTab(targetTab, focusTab = false, scrollTab = false) {
    const controlsId = targetTab.getAttribute("aria-controls");
    for (const tab of tabs) {
      const selected = tab === targetTab;
      tab.setAttribute("aria-selected", String(selected));
      tab.tabIndex = selected ? 0 : -1;
    }
    for (const panel of panels) {
      const active = panel.id === controlsId;
      panel.hidden = !active;
      if (active) panel.tabIndex = 0;
      else panel.removeAttribute("tabindex");
    }
    if (scrollTab) {
      targetTab.scrollIntoView({ block: "nearest", inline: "nearest" });
    }
    if (focusTab) targetTab.focus();
  }

  if (tabs.length > 0 && panels.length > 0) {
    selectTab(tabs[0], false, false);
    for (const tab of tabs) {
      tab.addEventListener("click", () => selectTab(tab, false, true));
      tab.addEventListener("keydown", (event) => {
        const index = tabs.indexOf(tab);
        if (event.key === "ArrowRight" || event.key === "ArrowDown") {
          event.preventDefault();
          selectTab(tabs[(index + 1) % tabs.length], true, true);
        } else if (event.key === "ArrowLeft" || event.key === "ArrowUp") {
          event.preventDefault();
          selectTab(tabs[(index - 1 + tabs.length) % tabs.length], true, true);
        } else if (event.key === "Home") {
          event.preventDefault();
          selectTab(tabs[0], true, true);
        } else if (event.key === "End") {
          event.preventDefault();
          selectTab(tabs[tabs.length - 1], true, true);
        }
      });
    }
  }

  const copyBtn = document.getElementById("copy-cmd");
  const buildCmd = document.getElementById("build-cmd");
  if (copyBtn && buildCmd && navigator.clipboard) {
    copyBtn.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(buildCmd.textContent.trim());
        copyBtn.textContent = "Copied";
        window.setTimeout(() => {
          copyBtn.textContent = "Copy";
        }, 1600);
      } catch {
        copyBtn.textContent = "Copy failed";
      }
    });
  }

  const canvas = document.getElementById("hero-canvas");
  if (canvas && canvas.getContext) {
    const ctx = canvas.getContext("2d");
    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    const rootStyle = getComputedStyle(document.documentElement);
    const accent = rootStyle.getPropertyValue("--color-accent").trim() || "oklch(74% 0.15 276)";
    const cool = rootStyle.getPropertyValue("--color-cool").trim() || "oklch(78% 0.11 220)";
    const rule = rootStyle.getPropertyValue("--color-rule").trim() || "oklch(31% 0.014 272)";

    const waves = [
      { y: 0.28, amp: 28, freq: 0.0022, speed: 0.00024, phase: 0.0, color: rule, alpha: 0.14, width: 18 },
      { y: 0.40, amp: 36, freq: 0.0018, speed: 0.00030, phase: 1.1, color: accent, alpha: 0.07, width: 30 },
      { y: 0.50, amp: 24, freq: 0.0025, speed: 0.00021, phase: 2.3, color: cool, alpha: 0.06, width: 22 },
      { y: 0.58, amp: 40, freq: 0.0016, speed: 0.00027, phase: 3.4, color: accent, alpha: 0.09, width: 38 },
      { y: 0.68, amp: 30, freq: 0.0023, speed: 0.00019, phase: 4.5, color: rule, alpha: 0.12, width: 24 },
      { y: 0.78, amp: 22, freq: 0.0027, speed: 0.00023, phase: 5.2, color: cool, alpha: 0.05, width: 16 }
    ];

    let width = 0;
    let height = 0;
    let dpr = 1;
    let visible = true;
    let rafId = 0;

    function resize() {
      const rect = canvas.getBoundingClientRect();
      dpr = Math.min(window.devicePixelRatio || 1, 2);
      width = rect.width;
      height = rect.height;
      canvas.width = Math.max(1, Math.floor(width * dpr));
      canvas.height = Math.max(1, Math.floor(height * dpr));
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      if (reducedMotion) draw(0);
    }

    function draw(now) {
      ctx.clearRect(0, 0, width, height);
      for (const w of waves) {
        ctx.beginPath();
        ctx.strokeStyle = w.color;
        ctx.globalAlpha = w.alpha;
        ctx.lineWidth = w.width;
        ctx.lineCap = "round";
        ctx.lineJoin = "round";
        const baseY = height * w.y;
        const drift = now * w.speed + w.phase;
        for (let x = 0; x <= width; x += 12) {
          const y =
            baseY +
            Math.sin(x * w.freq + drift) * w.amp +
            Math.cos(x * w.freq * 0.55 - drift * 0.7) * (w.amp * 0.45);
          if (x === 0) ctx.moveTo(x, y);
          else ctx.lineTo(x, y);
        }
        ctx.stroke();
      }
      ctx.globalAlpha = 1;
    }

    function frame(now) {
      if (!visible) {
        rafId = 0;
        return;
      }
      draw(now);
      rafId = window.requestAnimationFrame(frame);
    }

    resize();
    window.addEventListener("resize", resize);

    if (!reducedMotion) {
      const hero = canvas.closest(".hero");
      if (hero && "IntersectionObserver" in window) {
        new IntersectionObserver((entries) => {
          visible = entries[0].isIntersecting;
          if (visible && !rafId) rafId = window.requestAnimationFrame(frame);
        }).observe(hero);
      }
      rafId = window.requestAnimationFrame(frame);
    }
  }
})();
