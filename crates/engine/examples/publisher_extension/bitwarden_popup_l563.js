// Exercise Bitwarden's signed-out UI in the disposable publisher worker.
// The test never selects a server, inputs account information, or submits a form.
(function (url, action) {
    if (location.href.split("#", 1)[0] !== url) return false;
    const route = location.hash.split("?", 1)[0];

    function clickOnce(button) {
        if (!button || button.disabled || button.dataset.astraProbeClicked) return false;
        button.dataset.astraProbeClicked = "true";
        button.click();
        return true;
    }

    if (action === "open" && route === "#/default-password-manager-prompt") {
        clickOnce(document.querySelector("#default-password-manager-prompt_button_skip-for-now"));
        return false;
    }
    if (action === "open" && route === "#/intro-carousel") {
        const carouselLogin = Array.from(document.querySelectorAll("app-intro-carousel > button"))
            .find(button => button.getAttribute("buttontype") === "secondary"
                || /^log in$/i.test(button.textContent.trim()));
        clickOnce(document.querySelector("#welcome-page_button_log-in") || carouselLogin);
        return false;
    }
    if (route !== "#/login") return false;
    const trigger = document.querySelector("environment-selector button[aria-haspopup]");
    if (!trigger) return false;
    if (action === "open") return clickOnce(trigger);
    if (action !== "inspect" || trigger.getAttribute("aria-expanded") !== "true") return false;

    const labels = Array.from(document.querySelectorAll("[role='menu'] button[aria-pressed]"))
        .map(button => button.textContent.trim().toLowerCase());
    return labels.some(label => label === "bitwarden.com" || label === "vault.bitwarden.com")
        && labels.some(label => label === "bitwarden.eu" || label === "vault.bitwarden.eu");
})
