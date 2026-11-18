// Exercise autocomplete for the assign forms (grid bulk bar, card, detail
// panel). Picking a known exercise from #exercise-list (templates/
// _exercise_list.html) fills its category and, for exceptions such as wall
// sits and planks, its tracking mode. The "auto" tracking option is relabelled
// to show what the band does for the chosen category, mirroring MacroBand
// docs/ACTIVITY_SCORING.md §5.3. Delegated on document so htmx/SSE swaps of
// cards keep working without re-binding.
(function () {
    "use strict";

    var DEFAULT_TRACKING = {
        squat_lunge: "reps",
        push: "reps",
        pull: "reps",
        hinge: "reps",
        core: "reps",
        carry: "timed",
        stretch: "hold",
        mobility: "none",
        cardio: "none",
    };

    function lookup(name) {
        var list = document.getElementById("exercise-list");
        if (!list || !name) {
            return null;
        }
        var key = name.trim().toLowerCase();
        for (var i = 0; i < list.options.length; i++) {
            if (list.options[i].value.toLowerCase() === key) {
                return list.options[i];
            }
        }
        return null;
    }

    function refreshAuto(form) {
        var cat = form.querySelector('select[name="category"]');
        var trk = form.querySelector('select[name="tracking"]');
        if (!cat || !trk || !trk.options.length) {
            return;
        }
        var d = DEFAULT_TRACKING[cat.value];
        trk.options[0].textContent = d ? "auto (" + d + ")" : "auto";
    }

    function onExercise(input) {
        var opt = lookup(input.value);
        if (!opt) {
            return;
        }
        var form = input.form;
        var cat = form.querySelector('select[name="category"]');
        var trk = form.querySelector('select[name="tracking"]');
        if (cat && opt.dataset.category) {
            cat.value = opt.dataset.category;
        }
        if (trk) {
            trk.value = opt.dataset.tracking || "";
        }
        refreshAuto(form);
    }

    function handle(e) {
        var t = e.target;
        if (!t || !t.form) {
            return;
        }
        if (t.name === "exercise") {
            onExercise(t);
        } else if (t.name === "category") {
            refreshAuto(t.form);
        }
    }

    document.addEventListener("input", handle);
    document.addEventListener("change", handle);
})();
