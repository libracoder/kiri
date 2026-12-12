// The engine card folds to its name and memory bar, and remembers it.
(async () => {
const fails = [], check = (ok, msg) => { if (!ok) fails.push("FAIL " + msg); };
const vm = document.querySelector(".vm"), fold = document.getElementById("vm-fold");
const seen = (n) => !!n && getComputedStyle(n).display !== "none";
kiri.on({ type: "state", state: "running" });
check(!vm.classList.contains("shut") && fold.getAttribute("aria-expanded") === "true", "the card starts open");
check(document.getElementById("vm-state").getBoundingClientRect().width <= 1 && document.querySelector(".vm-id").title === "Running", "the state is the dot's tooltip, not a word on the card");
const dot = document.querySelector(".vm .dot").getBoundingClientRect(), box = vm.getBoundingClientRect();
check(dot.left - 3 >= box.left && getComputedStyle(document.querySelector(".vm-id")).overflow === "visible", "the dot and its ring are whole");
fold.click();
check(vm.classList.contains("shut") && fold.getAttribute("aria-expanded") === "false" && localStorage.getItem("kiri.vmfold") === "1", "the arrow folds the card and the choice is kept");
check(!seen(document.getElementById("vm-running")) && !seen(document.getElementById("vm-cpus")) && seen(document.getElementById("vm-mem")) && seen(vm.querySelector(".meter")) && seen(document.getElementById("vm-name")), "folded, it shows the name, the memory reading and its bar");
check(!seen(document.getElementById("vm-toggle")), "folded and running, the Stop button is hidden");
kiri.on({ type: "state", state: "stopped" });
check(seen(document.getElementById("vm-toggle")), "folded and off, the Start button stays");
fold.click();
check(!vm.classList.contains("shut") && seen(document.getElementById("vm-mem")) && localStorage.getItem("kiri.vmfold") === "", "the arrow opens it again");
report(fails.length ? fails : ["PASS the engine card folds and opens"]);
})();
