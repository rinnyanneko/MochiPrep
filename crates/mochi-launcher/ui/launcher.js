// Shared script for the launcher's own pages. Each page sets up only the parts it contains.
"use strict";

function invoke(command, args) {
  return window.__TAURI__.core.invoke(command, args);
}

function showError(message) {
  const error = document.getElementById("error");
  error.textContent = String(message);
  error.hidden = false;
}

function clearError() {
  document.getElementById("error").hidden = true;
}

function setUpTerms() {
  const text = document.getElementById("terms-text");
  const boxes = [document.getElementById("understand"), document.getElementById("accept")];
  const continueButton = document.getElementById("continue");
  const quitButton = document.getElementById("quit");
  const closeButton = document.getElementById("close");
  const hint = document.getElementById("hint");

  // The launcher sets this flag when the terms are reopened from the tray after acceptance:
  // there is nothing left to agree to, only to read.
  if (window.__MOCHIPREP_TERMS_READ_ONLY__ === true) {
    document.getElementById("consent").hidden = true;
    continueButton.hidden = true;
    quitButton.hidden = true;
    hint.hidden = true;
    closeButton.hidden = false;
    closeButton.addEventListener("click", () => invoke("close_terms").catch(showError));
    return;
  }

  // Consent counts only after the whole text has been on screen, so the boxes stay disabled
  // until the reader reaches the end.
  function reachedEnd() {
    return text.scrollTop + text.clientHeight >= text.scrollHeight - 4;
  }
  function unlockIfAtEnd() {
    if (!reachedEnd()) return;
    boxes.forEach((box) => { box.disabled = false; });
    hint.hidden = true;
  }
  function updateContinue() {
    continueButton.disabled = !boxes.every((box) => box.checked);
  }

  text.addEventListener("scroll", unlockIfAtEnd);
  window.addEventListener("resize", unlockIfAtEnd);
  boxes.forEach((box) => box.addEventListener("change", updateContinue));
  unlockIfAtEnd();

  continueButton.addEventListener("click", () => {
    continueButton.disabled = true;
    invoke("accept_terms").catch((error) => {
      showError(error);
      updateContinue();
    });
  });
  quitButton.addEventListener("click", () => invoke("decline_terms").catch(showError));
}

function setUpSettings() {
  const form = document.getElementById("settings-form");
  const port = document.getElementById("port");
  const autostart = document.getElementById("autostart");
  const checkUpdates = document.getElementById("check-updates");
  const desktopNotifications = document.getElementById("desktop-notifications");
  const updateChannel = document.getElementById("update-channel");
  const stablePlugins = document.getElementById("stable-plugins");
  const save = document.getElementById("save");
  const saved = document.getElementById("saved");
  let previous;

  // The form is locked until the stored settings arrive, and while a save is out: an edit made
  // meanwhile would be overwritten by the loaded values, or shown as "Saved." when it was not.
  function setLocked(locked) {
    port.disabled = locked;
    autostart.disabled = locked;
    checkUpdates.disabled = locked;
    desktopNotifications.disabled = locked;
    updateChannel.disabled = locked;
    save.disabled = locked;
  }

  function render(settings) {
    previous = settings;
    port.value = String(settings.port);
    autostart.checked = settings.autostart;
    checkUpdates.checked = settings.checkUpdates;
    desktopNotifications.checked = settings.desktopNotifications;
    updateChannel.querySelector('[value="dev"]').disabled = !settings.devAvailable;
    updateChannel.value = settings.updateChannel;
    warnAboutPlugins();
  }

  // Stable refuses the plugins of the Dev version installed now, whichever channel was saved.
  function warnAboutPlugins() {
    stablePlugins.hidden = !(previous?.installedChannel === "dev" && updateChannel.value === "stable");
  }

  setLocked(true);
  invoke("get_settings")
    .then((settings) => {
      render(settings);
      setLocked(false);
    })
    // Without the stored values a save would overwrite them with whatever the form holds.
    .catch(showError);

  // Any edit makes an earlier "Saved." stale.
  form.addEventListener("input", () => {
    saved.hidden = true;
    warnAboutPlugins();
  });
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    if (save.disabled) return;
    clearError();
    saved.hidden = true;
    setLocked(true);
    const changes = {};
    if (port.value !== String(previous.port)) changes.port = port.value;
    if (autostart.checked !== previous.autostart) changes.autostart = autostart.checked;
    if (checkUpdates.checked !== previous.checkUpdates) changes.checkUpdates = checkUpdates.checked;
    if (desktopNotifications.checked !== previous.desktopNotifications) changes.desktopNotifications = desktopNotifications.checked;
    if (updateChannel.value !== previous.updateChannel) changes.updateChannel = updateChannel.value;
    invoke("save_settings", { changes })
      .then((settings) => {
        render(settings);
        saved.hidden = false;
      })
      .catch(showError)
      .finally(() => setLocked(false));
  });
}

function setUpImport() {
  const importButton = document.getElementById("import");
  const skipButton = document.getElementById("skip");
  const working = document.getElementById("working");

  function setBusy(busy) {
    importButton.disabled = busy;
    skipButton.disabled = busy;
    working.hidden = !busy;
  }

  importButton.addEventListener("click", async () => {
    clearError();
    setBusy(true);
    try {
      const folder = await invoke("choose_import_folder");
      // A cancelled picker leaves the offer open.
      if (folder !== null) {
        await invoke("run_import", { folder });
      }
    } catch (error) {
      showError(error);
    } finally {
      setBusy(false);
    }
  });
  skipButton.addEventListener("click", () => invoke("skip_import").catch(showError));
}

function setUpPanel() {
  const status = document.getElementById("status");
  const armed = document.getElementById("armed");
  const button = (action) => document.querySelector(`[data-action="${action}"]`);

  function render(view) {
    status.textContent = view.status;
    armed.textContent = view.armed ?? "";
    armed.hidden = view.armed === null;
    button("open").disabled = !view.canOpenInterface;
    button("disarm").disabled = !view.canDisarmAll;
    // Present only when a check found a newer release, as in the tray.
    const update = button("update");
    update.textContent = view.update ?? "";
    update.hidden = view.update === null;
    update.dataset.updateAction = view.updateAction ?? "";
  }

  // Listening first, so a change between the two calls is not lost. Every state change emits an
  // event, and the event and the command answer travel separately, so the answer can arrive
  // after a newer event: once any event has arrived, the answer is older news and is dropped.
  let sawEvent = false;
  window.__TAURI__.event.listen("panel-state", (event) => {
    sawEvent = true;
    render(event.payload);
  })
    .then(() => invoke("panel_state"))
    .then((view) => {
      if (!sawEvent) render(view);
    })
    .catch(showError);
  document.querySelectorAll("[data-action]").forEach((element) => {
    element.addEventListener("click", () => {
      clearError();
      const action = element.dataset.action === "update" ? element.dataset.updateAction : element.dataset.action;
      if (action) invoke("panel_action", { action }).catch(showError);
    });
  });
}

if (document.body.classList.contains("terms")) {
  setUpTerms();
} else if (document.body.classList.contains("settings")) {
  setUpSettings();
} else if (document.body.classList.contains("import")) {
  setUpImport();
} else if (document.body.classList.contains("panel")) {
  setUpPanel();
}
