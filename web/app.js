(() => {
  const ARCH_NODES = {
    dns: {
      title: "Wildcard *.test DNS",
      summary: "Embedded DNS responder resolves every local project under *.test without manual /etc/hosts edits.",
      specs: [
        ["Resolver", "127.0.0.1:53535"],
        ["Domains", "https://<project>.test"],
        ["Hosts sync", "Automatic per project"],
        ["Health check", "Doctor DNS check"]
      ]
    },
    proxy: {
      title: "Caddy & Apache",
      summary: "Routes incoming requests to each project PHP-FPM socket with trusted local HTTPS certificates.",
      specs: [
        ["Ports", "80, 443, 2019"],
        ["Web servers", "Caddy, Apache httpd"],
        ["CA trust", "OS Keychain + Firefox NSS"],
        ["TLS", "Zero-warning local HTTPS"]
      ]
    },
    daemon: {
      title: "phloxd Supervisor",
      summary: "Background daemon supervising isolated PHP-FPM, Apache httpd, and Caddy processes with automatic crash recovery.",
      specs: [
        ["Process", "phloxd (native OS)"],
        ["Control", "Local IPC socket"],
        ["Manages", "PHP-FPM, Caddy, Apache"],
        ["Logs", "~/.phlox/logs/services/"]
      ]
    },
    php: {
      title: "Isolated PHP-FPM",
      summary: "Each project pins any PHP version from 5.x to 8.x or a custom PHP build URL, with shared php.ini editing.",
      specs: [
        ["Versions", "PHP 5.x to 8.x"],
        ["Custom", "Custom PHP URL support"],
        ["Config", "Shared php.ini editor"],
        ["Runtime", "Native OS binary"]
      ]
    },
    db: {
      title: "Database Engines",
      summary: "Optional per-project SQLite, MySQL, MariaDB, and PostgreSQL with isolated data directories and web UI shortcuts.",
      specs: [
        ["Engines", "SQLite, MySQL, MariaDB, PG"],
        ["Storage", "Isolated data directories"],
        ["Web UI", "phpMyAdmin, Adminer"],
        ["Access", "Per-project connection details"]
      ]
    },
    shim: {
      title: "Project-Aware CLI Shims",
      summary: "Run php and composer from any terminal directory and phlox-shim automatically resolves the active project runtime.",
      specs: [
        ["Binary", "phlox-shim"],
        ["PATH", "~/.phlox/bin"],
        ["Shims", "php, composer"],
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

  function selectTab(targetTab, focusTab = false) {
    const controlsId = targetTab.getAttribute("aria-controls");
    for (const tab of tabs) {
      const selected = tab === targetTab;
      tab.setAttribute("aria-selected", String(selected));
      tab.tabIndex = selected ? 0 : -1;
    }
    for (const panel of panels) {
      panel.hidden = panel.id !== controlsId;
    }
    if (focusTab) targetTab.focus();
  }

  if (tabs.length > 0 && panels.length > 0) {
    selectTab(tabs[0], false);
    for (const tab of tabs) {
      tab.addEventListener("click", () => selectTab(tab, false));
      tab.addEventListener("keydown", (event) => {
        const index = tabs.indexOf(tab);
        if (event.key === "ArrowRight" || event.key === "ArrowDown") {
          event.preventDefault();
          selectTab(tabs[(index + 1) % tabs.length], true);
        } else if (event.key === "ArrowLeft" || event.key === "ArrowUp") {
          event.preventDefault();
          selectTab(tabs[(index - 1 + tabs.length) % tabs.length], true);
        } else if (event.key === "Home") {
          event.preventDefault();
          selectTab(tabs[0], true);
        } else if (event.key === "End") {
          event.preventDefault();
          selectTab(tabs[tabs.length - 1], true);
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
})();
