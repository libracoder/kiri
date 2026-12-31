/* ---- Machines page: real Kiri Linux machines on the window's table, header, tabs and dialogs ---- */
/* Spliced into index.html by assemble.rs and scripts/ui-test.py. */

const M_LOGO = {
  ubuntu: ["E95420", "M17.61.455a3.41 3.41 0 0 0-3.41 3.41 3.41 3.41 0 0 0 3.41 3.41 3.41 3.41 0 0 0 3.41-3.41 3.41 3.41 0 0 0-3.41-3.41zM12.92.8C8.923.777 5.137 2.941 3.148 6.451a4.5 4.5 0 0 1 .26-.007 4.92 4.92 0 0 1 2.585.737A8.316 8.316 0 0 1 12.688 3.6 4.944 4.944 0 0 1 13.723.834 11.008 11.008 0 0 0 12.92.8zm9.226 4.994a4.915 4.915 0 0 1-1.918 2.246 8.36 8.36 0 0 1-.273 8.303 4.89 4.89 0 0 1 1.632 2.54 11.156 11.156 0 0 0 .559-13.089zM3.41 7.932A3.41 3.41 0 0 0 0 11.342a3.41 3.41 0 0 0 3.41 3.409 3.41 3.41 0 0 0 3.41-3.41 3.41 3.41 0 0 0-3.41-3.41zm2.027 7.866a4.908 4.908 0 0 1-2.915.358 11.1 11.1 0 0 0 7.991 6.698 11.234 11.234 0 0 0 2.422.249 4.879 4.879 0 0 1-.999-2.85 8.484 8.484 0 0 1-.836-.136 8.304 8.304 0 0 1-5.663-4.32zm11.405.928a3.41 3.41 0 0 0-3.41 3.41 3.41 3.41 0 0 0 3.41 3.41 3.41 3.41 0 0 0 3.41-3.41 3.41 3.41 0 0 0-3.41-3.41z"],
  debian: ["A81D33", "M13.88 12.685c-.4 0 .08 .2 .601 .28 .14-.1 .27-.22 .39-.33a3.001 3.001 0 01-.99 .05m2.14-.53c.23-.33 .4-.69 .47-1.06-.06 .27-.2 .5-.33 .73-.75 .47-.07-.27 0-.56-.8 1.01-.11 .6-.14 .89m.781-2.05c.05-.721-.14-.501-.2-.221 .07 .04 .13 .5 .2 .22M12.38 .31c.2 .04 .45 .07 .42 .12 .23-.05 .28-.1-.43-.12m.43 .12l-.15 .03 .14-.01V.43m6.633 9.944c.02 .64-.2 .95-.38 1.5l-.35 .181c-.28 .54 .03 .35-.17 .78-.44 .39-1.34 1.22-1.62 1.301-.201 0 .14-.25 .19-.34-.591 .4-.481 .6-1.371 .85l-.03-.06c-2.221 1.04-5.303-1.02-5.253-3.842-.03 .17-.07 .13-.12 .2a3.551 3.552 0 012.001-3.501 3.361 3.362 0 013.732 .48 3.341 3.342 0 00-2.721-1.3c-1.18 .01-2.281 .76-2.651 1.57-.6 .38-.67 1.47-.93 1.661-.361 2.601 .66 3.722 2.38 5.042 .27 .19 .08 .21 .12 .35a4.702 4.702 0 01-1.53-1.16c.23 .33 .47 .66 .8 " +
      ".91-.55-.18-1.27-1.3-1.48-1.35 .93 1.66 3.78 2.921 5.261 2.3a6.203 6.203 0 01-2.33-.28c-.33-.16-.77-.51-.7-.57a5.802 5.803 0 005.902-.84c.44-.35 .93-.94 1.07-.95-.2 .32 .04 .16-.12 .44 .44-.72-.2-.3 .46-1.24l.24 .33c-.09-.6 .74-1.321 .66-2.262 .19-.3 .2 .3 0 .97 .29-.74 .08-.85 .15-1.46 .08 .2 .18 .42 .23 .63-.18-.7 .2-1.2 .28-1.6-.09-.05-.28 .3-.32-.53 0-.37 .1-.2 .14-.28-.08-.05-.26-.32-.38-.861 .08-.13 .22 .33 .34 .34-.08-.42-.2-.75-.2-1.08-.34-.68-.12 .1-.4-.3-.34-1.091 .3-.25 .34-.74 .54 .77 .84 1.96 .981 2.46-.1-.6-.28-1.2-.49-1.76 .16 .07-.26-1.241 .21-.37A7.823 7.824 0 0017.702 1.6c.18 .17 .42 .39 .33 .42-.75-.45-.62-.48-.73-.67-.61-.25-.65 .02-1.06 0C15.082 .73 14.862 .8 13.8 .4l.05 .23c-.77-.25-.9 .1-1.73 0-.05-.04 .27-.14 .53-.18-.741 .1-.701-.14-1.431 .03 .17-.13 .36-.21 " +
      ".55-.32-.6 .04-1.44 .35-1.18 .07C9.6 .68 7.847 1.3 6.867 2.22L6.838 2c-.45 .54-1.96 1.611-2.08 2.311l-.131 .03c-.23 .4-.38 .85-.57 1.261-.3 .52-.45 .2-.4 .28-.6 1.22-.9 2.251-1.16 3.102 .18 .27 0 1.65 .07 2.76-.3 5.463 3.84 10.776 8.363 12.006 .67 .23 1.65 .23 2.49 .25-.99-.28-1.12-.15-2.08-.49-.7-.32-.85-.7-1.34-1.13l.2 .35c-.971-.34-.57-.42-1.361-.67l.21-.27c-.31-.03-.83-.53-.97-.81l-.34 .01c-.41-.501-.63-.871-.61-1.161l-.111 .2c-.13-.21-1.52-1.901-.8-1.511-.13-.12-.31-.2-.5-.55l.14-.17c-.35-.44-.64-1.02-.62-1.2 .2 .24 .32 .3 .45 .33-.88-2.172-.93-.12-1.601-2.202l.15-.02c-.1-.16-.18-.34-.26-.51l.06-.6c-.63-.74-.18-3.102-.09-4.402 .07-.54 .53-1.1 .88-1.981l-.21-.04c.4-.71 2.341-2.872 3.241-2.761 .43-.55-.09 0-.18-.14 .96-.991 1.26-.7 1.901-.88 .7-.401-.6 .16-.27-.151 1.2-.3 .85-.7 " +
      "2.421-.85 .16 .1-.39 .14-.52 .26 1-.49 3.151-.37 4.562 .27 1.63 .77 3.461 3.011 3.531 5.132l.08 .02c-.04 .85 .13 1.821-.17 2.711l.2-.42M9.54 13.236l-.05 .28c.26 .35 .47 .73 .8 1.01-.24-.47-.42-.66-.75-1.3m.62-.02c-.14-.15-.22-.34-.31-.52 .08 .32 .26 .6 .43 .88l-.12-.36m10.945-2.382l-.07 .15c-.1 .76-.34 1.511-.69 2.212 .4-.73 .65-1.541 .75-2.362M12.45 .12c.27-.1 .66-.05 .95-.12-.37 .03-.74 .05-1.1 .1l.15 .02M3.006 5.142c.07 .57-.43 .8 .11 .42 .3-.66-.11-.18-.1-.42m-.64 2.661c.12-.39 .15-.62 .2-.84-.35 .44-.17 .53-.2 .83"],
  alpine: ["0D597F", "M5.998 1.607L0 12l5.998 10.393h12.004L24 12 18.002 1.607H5.998zM9.965 7.12L12.66 9.9l1.598 1.595.002-.002 2.41 2.363c-.2.14-.386.252-.563.344a3.756 3.756 0 01-.496.217 2.702 2.702 0 01-.425.111c-.131.023-.25.034-.358.034-.13 0-.242-.014-.338-.034a1.317 1.317 0 01-.24-.072.95.95 0 01-.2-.113l-1.062-1.092-3.039-3.041-1.1 1.053-3.07 3.072a.974.974 0 01-.2.111 1.274 1.274 0 01-.237.073c-.096.02-.209.033-.338.033-.108 0-.227-.009-.358-.031a2.7 2.7 0 01-.425-.114 3.748 3.748 0 01-.496-.217 5.228 5.228 0 01-.563-.343l6.803-6.727zm4.72.785l4.579 4.598 1.382 1.353a5.24 5.24 0 01-.564.344 3.73 3.73 0 01-.494.217 2.697 2.697 0 01-.426.111c-.13.023-.251.034-.36.034-.129 0-.241-.014-.337-.034a1.285 1.285 0 01-.385-.146c-.033-.02-.05-.036-.053-.04l-1.232-1.218-2.111-2.111-.334.334L12.79 9.8l1.896-1.897zm-5.966 4.12v2.529a2.128 2.128 0 01-.356-.035 2.765 2.765 0 01-.422-.116 3.708 3.708 0 01-.488-.214 5.217 5.217 0 01-.555-.34l1.82-1.825Z"],
  fedora: ["51A2DA", "M12.001 0C5.376 0 .008 5.369.004 11.992H.002v9.287h.002A2.726 2.726 0 0 0 2.73 24h9.275c6.626-.004 11.993-5.372 11.993-11.997C23.998 5.375 18.628 0 12 0zm2.431 4.94c2.015 0 3.917 1.543 3.917 3.671 0 .197.001.395-.03.619a1.002 1.002 0 0 1-1.137.893 1.002 1.002 0 0 1-.842-1.175 2.61 2.61 0 0 0 .013-.337c0-1.207-.987-1.672-1.92-1.672-.934 0-1.775.784-1.777 1.672.016 1.027 0 2.046 0 3.07l1.732-.012c1.352-.028 1.368 2.009.016 1.998l-1.748.013c-.004.826.006.677.002 1.093 0 0 .015 1.01-.016 1.776-.209 2.25-2.124 4.046-4.424 4.046-2.438 0-4.448-1.993-4.448-4.437.073-2.515 2.078-4.492 4.603-4.469l1.409-.01v1.996l-1.409.013h-.007c-1.388.04-2.577.984-2.6 2.47a2.438 2.438 0 0 0 2.452 2.439c1.356 0 2.441-.987 2.441-2.437l-.001-7.557c0-.14.005-.252.02-.407.23-1.848 1.883-3.256 3.754-3.256z"],
  arch: ["1793D1", "M11.39.605C10.376 3.092 9.764 4.72 8.635 7.132c.693.734 1.543 1.589 2.923 2.554-1.484-.61-2.496-1.224-3.252-1.86C6.86 10.842 4.596 15.138 0 23.395c3.612-2.085 6.412-3.37 9.021-3.862a6.61 6.61 0 01-.171-1.547l.003-.115c.058-2.315 1.261-4.095 2.687-3.973 1.426.12 2.534 2.096 2.478 4.409a6.52 6.52 0 01-.146 1.243c2.58.505 5.352 1.787 8.914 3.844-.702-1.293-1.33-2.459-1.929-3.57-.943-.73-1.926-1.682-3.933-2.713 1.38.359 2.367.772 3.137 1.234-6.09-11.334-6.582-12.84-8.67-17.74zM22.898 21.36v-.623h-.234v-.084h.562v.084h-.234v.623h.331v-.707h.142l.167.5.034.107a2.26 2.26 0 01.038-.114l.17-.493H24v.707h-.091v-.593l-.206.593h-.084l-.205-.602v.602h-.091"],
  rocky: ["10B981", "M23.332 15.957c.433-1.239.668-2.57.668-3.957 0-6.627-5.373-12-12-12S0 5.373 0 12c0 3.28 1.315 6.251 3.447 8.417L15.62 8.245l3.005 3.005zm-2.192 3.819l-5.52-5.52L6.975 22.9c1.528.706 3.23 1.1 5.025 1.1 3.661 0 6.94-1.64 9.14-4.224z"],
  opensuse: ["73BA25", "M10.724 0a12 12 0 0 0-9.448 4.623c1.464 .391 2.5 .727 2.81 .832 .005-.19 .037-1.893 .037-1.893s.004-.04 .025-.06c.026-.026 .065-.018 .065-.018 .385 .056 8.602 1.274 12.066 3.292 .427 .25 .638 .517 .902 .786 .958 .99 2.223 5.108 2.359 5.957 .005 .033-.036 .07-.054 .083a5.177 5.177 0 0 1-.313 .228c-.82 .55-2.708 1.872-5.13 1.656-2.176-.193-5.018-1.44-8.445-3.699 .336 .79 .668 1.58 1 2.371 .497 .258 5.287 2.7 7.651 2.651 1.904-.04 3.941-.968 4.756-1.458 0 0 .179-.108 .257-.048 .085 .066 .061 .167 .041 .27-.05 .234-.164 .66-.242 .863l-.065 .165c-.093 .25-.183 .482-.356 .625-.48 .436-1.246 .784-2.446 1.305-1.855 .812-4.865 1.328-7.66 1.31-1.001-.022-1.968-.133-2.817-.232-1.743-.197-3.161-.357-4.026 .269A12 12 0 0 0 10.724 24a12 12 0 0 0 12-12 12 12 0 0 0-12-12zM13.4 6.963a3.503 3.503 0 0 " +
      "0-2.521 .942 3.498 3.498 0 0 0-1.114 2.449 3.528 3.528 0 0 0 3.39 3.64 3.48 3.48 0 0 0 2.524-.946 3.504 3.504 0 0 0 1.114-2.446 3.527 3.527 0 0 0-3.393-3.64zm-.03 1.035a2.458 2.458 0 0 1 2.368 2.539 2.43 2.43 0 0 1-.774 1.706 2.456 2.456 0 0 1-1.762 .659 2.461 2.461 0 0 1-2.364-2.542c.02-.655 .3-1.26 .777-1.707a2.419 2.419 0 0 1 1.756-.655zm.402 1.23c-.602 0-1.087 .325-1.087 .727 0 .4 .485 .725 1.087 .725 .6 0 1.088-.326 1.088-.725 0-.402-.487-.726-1.088-.726Z"],
};

/* Every version offered: tag, name, [download MB, unpacked MB] for Arm then x86-64, last month of updates, a note. */
const M_VERS = {
  ubuntu: [["24.04", "24.04 LTS", [29, 103], [29.8, 81], "May 2029", "Most guides"], ["26.04", "26.04 LTS", [41.1, 133], [42.2, 113], "May 2031", "Newest LTS"], ["22.04", "22.04 LTS", [27.8, 72], [29.9, 81], "June 2027", "Older"]],
  debian: [["trixie", "13", [49.9, 146], [49.5, 124], "June 2030", "Newest"], ["bookworm", "12", [48.4, 144], [48.5, 121], "June 2028", "Older"]],
  alpine: [["3.22", "3.22", [4.1, 9], [3.8, 9], "May 2027", "Kiri's choice"], ["3.25", "3.25", [4.2, 9], [3.9, 9], "Nov 2028", "Newest"], ["edge", "edge", [4.2, 9], [3.9, 9], "Rolling", "Can break"]],
  fedora: [["44", "44", [66.2, 201], [69.8, 191], "June 2027", "Settled"], ["45", "45", [68.3, 206], [71.9, 198], "Dec 2027", "Newest"]],
  arch: [["latest", "Rolling", null, [133.8, 410], "Rolling", "Always the latest"]],
  rocky: [["9", "9", [67.5, 202], [69.1, 187], "May 2032", "Widely used"], ["10", "10", [69.7, 210], [71.4, 193], "May 2035", "Newest"], ["8", "8", [72.2, 227], [72.9, 204], "May 2029", "Older"]],
  opensuse: [["latest", "Tumbleweed", [39.2, 118], [43.8, 115], "Rolling", "Always updating"]],
};

const M_DIST = {
  ubuntu: ["Ubuntu", "24.04", "ubuntu:24.04"],
  debian: ["Debian", "13", "debian:trixie"],
  alpine: ["Alpine", "3.22", "alpine:3.22"],
  fedora: ["Fedora", "44", "fedora:44"],
  arch: ["Arch", "rolling", "archlinux:latest"],
  rocky: ["Rocky", "9", "rockylinux:9"],
  opensuse: ["openSUSE", "Tumbleweed", "opensuse/tumbleweed:latest"],
};

const M_DEFAULT_TAG = { ubuntu: "24.04", debian: "trixie", alpine: "3.22", fedora: "44", arch: "latest", rocky: "9", opensuse: "latest" };

const M_ABOUT = {
  ubuntu: ["Most guides use it. Start here.", "apt"],
  debian: ["Steady, slow to change. For servers.", "apt"],
  alpine: ["Tiny and quick. For small tools.", "apk"],
  fedora: ["Newer tools, sooner.", "dnf"],
  arch: ["Always the latest. You set it up.", "pacman"],
  rocky: ["Works like Red Hat's Linux.", "dnf"],
  opensuse: ["Always updating, tested first.", "zypper"],
};

const M_ABOUT_SHORT = {
  ubuntu: "Most guides use it.",
  debian: "Steady. Good for servers.",
  alpine: "Tiny and quick.",
  fedora: "Newer tools, sooner.",
  arch: "Always the latest.",
  rocky: "Like Red Hat's Linux.",
  opensuse: "Always new, but tested.",
  custom: "An image name, or a file.",
};

const M_REC_LOGO = {
  node: ["5FA04E", "M12 24c-.3 0-.6-.1-.9-.2l-2.9-1.7c-.4-.2-.2-.3-.1-.4c.6-.2.7-.2 1.3-.6c.1 0 .2 0 .2 0l2.3 1.3c.1 0 .2 0 .3 0l8.8-5.1c.1 0 .1-.1.1-.2V6.9c0-.1-.1-.2-.1-.2l-8.8-5.1c-.1 0-.2 0-.3 0L3.1 6.7C3 6.7 2.9 6.8 2.9 6.9v10.2c0 .1.1.2.1.2l2.4 1.4c1.3.7 2.1-.1 2.1-.9V7.8c0-.1.1-.3.3-.3h1.1c.1 0 .3.1.3.3v10c0 1.7-.9 2.7-2.6 2.7c-.5 0-.9 0-2-.6L2.3 18.7c-.6-.3-.9-.9-.9-1.6V6.9c0-.7.4-1.3.9-1.6l8.8-5.1c.6-.3 1.3-.3 1.8 0l8.8 5.1c.6.3.9.9.9 1.6v10.2c0 .7-.4 1.3-.9 1.6l-8.8 5.1C12.6 23.9 12.3 24 12 24zM19.1 14c0-1.9-1.3-2.4-4-2.8c-2.7-.4-3-.5-3-1.2c0-.5.2-1.2 2.3-1.2c1.8 0 2.5.4 2.7 1.6c0 .1.1.2.2.2h1.1c.1 0 .1 0 .2-.1c0-.1.1-.1.1-.2c-.2-2.1-1.6-3.1-4.4-3.1c-2.5 0-4 1.1-4 2.8c0 1.9 1.5 2.5 3.9 2.7c2.9.3 3.1.7 3.1 1.3c0 1-.8 1.4-2.6 1.4c-2.3 0-2.8-.6-3-1.7c0-.1-.1-.2-.3-.2h-1.1c-.1 0-.3.1-.3.3c0 1.5.8 3.2 4.7 3.2C17.5 17 19.1 15.9 19.1 14z"],
  python: ["3776AB", "M14.2.2l.9.2.7.3.6.3.5.3.3.3.2.3.2.3.1.3 0 .3 0 .2 0 .1V8.5l-.1.6-.1.6-.2.5-.3.4-.3.3-.3.2-.3.2-.3.1-.3.1-.3.1-.3 0-.2 0H8.8l-.7.1-.6.1-.5.2-.4.3-.3.3-.3.3-.2.4-.1.4-.1.3-.1.3 0 .3 0 .2v3.1H3.2l-.2 0-.3-.1-.3-.1-.3-.2-.4-.3-.4-.4-.3-.5-.3-.6-.3-.7-.2-.9-.1-1.1-.1-1.2.1-1.2.2-1 .2-.9.3-.7.4-.6.4-.4.4-.3.4-.2.4-.2.4-.1.3-.1.2 0h.2l.1 0h8.2v-.8H6.2l0-2.8 0-.4.1-.3.1-.3.2-.3.2-.3.3-.2.4-.2.4-.2.5-.1.6-.1.6-.1.7-.1.8 0 .8 0 1.3.1zm-6.3 2l-.2.3-.1.4.1.4.2.3.3.2.4.1.4-.1.3-.2.2-.3.1-.4-.1-.4-.2-.3-.3-.2-.4-.1-.4.1zm13.1 4l.3.1.3.1.3.2.4.3.4.3.3.5.3.6.3.7.2.9.1 1 .1 1.2-.1 1.2-.2 1-.2.9-.3.7-.4.6-.4.5-.4.3-.4.2-.4.2-.4.1-.3.1-.2 0-.2 0h-8.2v.8h5.8l0 2.8 0 .4-.1.3-.1.3-.2.3-.2.2-.3.2-.4.2-.4.2-.5.1-.6.1-.6.1-.7.1-.8 0-.8 0-1.3 0-1.1-.1-.9-.2-.7-.2-.6-.3-.5-.3-.3-.3-.2-.3-.2-.3-.1-.3 0-.2 0-.2 0-.1v-5.3l.1-.6.1-.5.2-.5.3-.4.3-.3.3-.2.3-.2.3-.1.3-.1.3-.1.3 0 .2 0 .1 0h5.8l.7-.1.6-.1.5-.2.4-.3.3-.3.3-.3.2-.4.1-.4.1-.3.1-.3 0-.3 0-.2V6.1h2.1l.1 0zm-6.5 14.2l-.2.3-.1.4.1.4.2.3.3.2.4.1.4-.1.3-.2.2-.3.1-.4-.1-.4-.2-.3-.3-.2-.4-.1-.4.1z"],
  rust: ["000000", "M23.8 11.7l-1-.6a13.7 13.7 0 0 0 0-.3l.9-.8a.3 .3 0 0 0-.1-.6l-1.1-.4a8.5 8.5 0 0 0-.1-.3l.7-1a.3 .3 0 0 0-.2-.5l-1.2-.2a9.4 9.4 0 0 0-.1-.3l.5-1.1a.3 .3 0 0 0 0-.3 .3 .3 0 0 0-.3-.2l-1.2 0a6.7 6.7 0 0 0-.2-.2l.3-1.2a.3 .3 0 0 0-.4-.4l-1.2 .3a14 14 0 0 0-.2-.2l0-1.2a.3 .3 0 0 0-.5-.3l-1.1 .5c-.1 0-.2-.1-.3-.1l-.2-1.2A.3 .3 0 0 0 16.3 1l-1 .7a8.5 8.5 0 0 0-.3-.1l-.4-1.1a.3 .3 0 0 0-.6-.1l-.8 .9a9.3 9.3 0 0 0-.3 0L12.3 .2a.3 .3 0 0 0-.6 0l-.6 1a13.7 13.7 0 0 0-.3 0L10 .3a.3 .3 0 0 0-.6 .1l-.4 1.1c-.1 0-.2 .1-.3 .1L7.7 1a.3 .3 0 0 0-.5 .2L7 2.3a9.4 9.4 0 0 0-.3 .1l-1.1-.5a.3 .3 0 0 0-.5 .3l0 1.2a8 8 0 0 0-.2 .2L3.8 3.4a.3 .3 0 0 0-.4 .4l.3 1.2c-.1 .1-.1 .2-.2 .2l-1.2 0a.3 .3 0 0 0-.3 .5l.5 1.1a9.2 9.2 0 0 0-.1 .3l-1.2 .2a.3 .3 0 0 0-.2 .5l.7 1a13.3 13.3 0 0 0-.1 .3l-1.1 .4a.3 .3 0 0 0-.1 " +
      ".6l.9 .8a9.3 9.3 0 0 0 0 .3l-1 .6a.3 .3 0 0 0 0 .6l1 .6c0 .1 0 .2 0 .3l-.9 .8a.3 .3 0 0 0 .1 .6l1.1 .4c0 .1 .1 .2 .1 .3l-.7 1a.3 .3 0 0 0 .2 .5l1.2 .2c0 .1 .1 .2 .1 .3l-.5 1.1a.3 .3 0 0 0 .3 .5l1.2 0c.1 .1 .1 .2 .2 .2l-.3 1.2a.3 .3 0 0 0 .4 .4l1.2-.3c.1 .1 .2 .1 .2 .2l0 1.2a.3 .3 0 0 0 .5 .3l1.1-.5c.1 0 .2 .1 .3 .1l.2 1.2a.3 .3 0 0 0 .5 .2l1-.7a9.3 9.3 0 0 0 .3 .1l.4 1.1a.3 .3 0 0 0 .6 .1l.8-.9c.1 0 .2 0 .3 0l.6 1a.3 .3 0 0 0 .6 0l.6-1c.1 0 .2 0 .3 0l.8 .9a.3 .3 0 0 0 .6-.1l.4-1.1a8.5 8.5 0 0 0 .3-.1l1 .7a.3 .3 0 0 0 .5-.2l.2-1.2c.1 0 .2-.1 .3-.1l1.1 .5a.3 .3 0 0 0 .5-.3l0-1.2a6.7 6.7 0 0 0 .2-.2l1.2 .3a.3 .3 0 0 0 .4-.4l-.3-1.2c.1-.1 .1-.2 .2-.2l1.2 0a.3 .3 0 0 0 .3-.5l-.5-1.1c0-.1 .1-.2 .1-.3l1.2-.2a.3 .3 0 0 0 .2-.5l-.7-1 .1-.3 1.1-.4a.3 .3 0 0 0 .1-.6l-.9-.8c0-.1 0-.2 0-.3l1-.6a.3 .3 0 " +
      "0 0 0-.6zm-6.7 8.4a.7 .7 0 0 1 .3-1.4 .7 .7 0 1 1-.3 1.4zm-.3-2.3a.6 .6 0 0 0-.8 .5l-.4 1.7c-1.1 .5-2.3 .8-3.6 .8a8.7 8.7 0 0 1-3.7-.8l-.4-1.7a.6 .6 0 0 0-.8-.5l-1.5 .3a8.7 8.7 0 0 1-.8-.9h7.2c.1 0 .1 0 .1-.1v-2.5c0-.1-.1-.1-.1-.1h-2.1v-1.6h2.3c.2 0 1.1 .1 1.4 1.2 .1 .4 .3 1.5 .4 1.9 .1 .4 .7 1.2 1.3 1.2h3.6a.7 .7 0 0 0 .1 0 8.8 8.8 0 0 1-.8 1zM6.8 20a.7 .7 0 1 1-.3-1.4 .7 .7 0 0 1 .3 1.4zM4.1 9a.7 .7 0 1 1-1.3 .6 .7 .7 0 0 1 1.3-.6zm-.8 2l1.5-.7a.7 .7 0 0 0 .3-.9l-.3-.7h1.2v5.6H3.6a8.8 8.8 0 0 1-.3-3.3zm6.7-.5V8.8h3c.2 0 1.1 .2 1.1 .9 0 .6-.7 .8-1.3 .8zm10.8 1.5c0 .2 0 .4 0 .7h-.9c-.1 0-.1 .1-.1 .1v.4c0 1-.5 1.2-1 1.2-.5 .1-1-.2-1-.5-.3-1.5-.7-1.8-1.4-2.4 .9-.6 1.8-1.4 1.8-2.5 0-1.2-.8-1.9-1.4-2.3-.8-.5-1.6-.6-1.9-.6H5.5a8.8 8.8 0 0 1 4.9-2.8l1.1 1.2a.6 .6 0 0 0 .9 0l1.2-1.2a8.8 8.8 0 0 1 " +
      "6 4.3l-.8 1.9a.7 .7 0 0 0 .3 .9l1.6 .7c0 .3 0 .6 0 .9zm-9.3-9.6a.7 .7 0 1 1 1 1 .7 .7 0 0 1-1-1zm8.3 6.7a.7 .7 0 0 1 .9-.4 .7 .7 0 1 1-.9 .4z"],
};

const M_KINDS = [...Object.keys(M_DIST), "custom"];
const mHasOwn = (obj, k) => typeof k === "string" && Object.prototype.hasOwnProperty.call(obj, k);
const mNameOf = (k) => (k === "custom" ? "Custom" : mHasOwn(M_DIST, k) ? M_DIST[k][0] : "Custom");
const mDistroVars = (k) => {
  if (k === "custom" || !mHasOwn(M_LOGO, k)) return "--dc:var(--faint);--dc-d:var(--muted);--dc-l:var(--muted);--dc-sw:var(--blue)";
  const hex = M_LOGO[k][0];
  const n = parseInt(hex, 16);
  const lum = (0.2126 * (n >> 16) + 0.7152 * ((n >> 8) & 255) + 0.0722 * (n & 255)) / 255;
  const darkFg = lum < 0.22 ? `color-mix(in srgb,#${hex} 46%,var(--text))` : `#${hex}`;
  const lightFg = lum > 0.36 ? `color-mix(in srgb,#${hex} 88%,var(--text))` : `#${hex}`;
  return `--dc:#${hex};--dc-d:${darkFg};--dc-l:${lightFg};--dc-sw:#${hex}`;
};
const mLogoSvg = (k) => {
  if (k === "custom" || !mHasOwn(M_LOGO, k)) return `<svg viewBox="0 0 256 256" aria-hidden="true"><path d="${PH.cube}"/></svg>`;
  return `<svg viewBox="0 0 24 24" aria-hidden="true"><path d="${M_LOGO[k][1]}"/></svg>`;
};
const mRecIcon = (v) => {
  if (!mHasOwn(M_REC_LOGO, v)) return `<svg class="ssi" viewBox="0 0 256 256" style="fill:var(--muted)" aria-hidden="true"><path d="${v === "file" ? PH.shell : PH.minus}"/></svg>`;
  const c = tile(M_REC_LOGO[v]).match(/color:([^"]+)"><svg/)?.[1] || "currentColor";
  return `<svg class="ssi" viewBox="0 0 24 24" style="fill:${c}" aria-hidden="true"><path d="${M_REC_LOGO[v][1]}"/></svg>`;
};
window.ssIcon = (o) => (o.parentNode?.id === "n-rec" ? mRecIcon(o.value) : "");

/* Chip and stick resource gauges for New machine dialog */
const mGridOf = (n) => {
  for (let r = Math.floor(Math.sqrt(n)); r > 1; r--) {
    if (n % r === 0 && n / r / r <= 2.5) return [n / r, r];
  }
  const c = Math.ceil(Math.sqrt(n));
  return [c, Math.ceil(n / c)];
};
const mCpuChipSvg = (lit, n) => {
  const [c, r] = mGridOf(n), g = 2, w = (24 - (c - 1) * g) / c, h = (24 - (r - 1) * g) / r;
  let o = "";
  for (const k of [15, 21, 27, 33]) {
    o += `<path class="ghost" d="M${k} 7V2.5M${k} 41v4.5M7 ${k}H2.5M41 ${k}h4.5"/>`;
  }
  o += `<rect class="soft" x="7" y="7" width="34" height="34" rx="6"/>`;
  for (let i = 0; i < n; i++) {
    const x = 12 + (i % c) * (w + g), y = 12 + Math.floor(i / c) * (h + g), rx = Math.min(1.8, w / 3);
    const fill = Math.max(0, Math.min(1, lit - i));
    if (fill >= 0.999) {
      o += `<rect class="lit" x="${x}" y="${y}" width="${w}" height="${h}" rx="${rx}"/>`;
    } else {
      o += `<rect class="ghost" x="${x}" y="${y}" width="${w}" height="${h}" rx="${rx}"/>`;
      if (fill > 0.001) o += `<rect class="lit" x="${x}" y="${y}" width="${Math.max(2, w * fill)}" height="${h}" rx="${rx}"/>`;
    }
  }
  return `<svg viewBox="0 0 48 48" style="width:48px" aria-hidden="true">${o}</svg>`;
};
const mMemStickSvg = (p) => {
  const clamped = Math.max(0, Math.min(1, p));
  let o = `<path class="soft" d="M5 12h62a3 3 0 0 1 3 3v3.5a2.5 2.5 0 0 0 0 5V33a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2v-9.5a2.5 2.5 0 0 0 0-5V15a3 3 0 0 1 3-3Z"/>`;
  for (let i = 0; i < 4; i++) {
    const x = 8.5 + i * 14.5, k = Math.max(0, Math.min(1, clamped * 4 - i));
    o += `<rect class="ghost" x="${x}" y="16.5" width="11.5" height="13" rx="1.8"/>`;
    if (k > 0.001) o += `<rect class="lit" x="${x}" y="16.5" width="${Math.max(2, 11.5 * k)}" height="13" rx="1.8"/>`;
  }
  for (let x = 7; x < 67; x += 4) {
    if (x !== 35) o += `<path class="ghost" d="M${x} 35v3.5"/>`;
  }
  return `<svg viewBox="0 0 72 48" style="width:72px" aria-hidden="true">${o}</svg>`;
};
const mDiskSvg = (p) => {
  const clamped = Math.max(0, Math.min(1, p));
  let o = `<rect class="soft" x="4" y="13" width="64" height="22" rx="4"/>`;
  for (let i = 0; i < 4; i++) {
    const x = 9 + i * 13, k = Math.max(0, Math.min(1, clamped * 4 - i));
    o += `<rect class="ghost" x="${x}" y="18" width="10" height="12" rx="1.8"/>`;
    if (k > 0.001) o += `<rect class="lit" x="${x}" y="18" width="${Math.max(2, 10 * k)}" height="12" rx="1.8"/>`;
  }
  o += `<circle class="soft" cx="62" cy="24" r="2"/>`;
  return `<svg viewBox="0 0 72 48" style="width:72px" aria-hidden="true">${o}</svg>`;
};

const M_LOW = { cpu: 0.1, mem: 128, disk: 64 };
const M_DISK_STOPS = [64, 128, 256, 512, 1024, 2048, 5120, 10240, 20480, 32768, 49152, 65536];
const mDiskStep = (cur, d, low, high) => {
  const stops = new Set([low, high]);
  for (const s of M_DISK_STOPS) if (s >= low && s <= high) stops.add(s);
  for (let s = 65536 + 32768; s < high; s += 32768) if (s >= low) stops.add(s);
  const sorted = [...stops].sort((a, b) => a - b);
  if (d > 0) return sorted.find((s) => s > cur + 1e-6) ?? high;
  for (let i = sorted.length - 1; i >= 0; i--) if (sorted[i] < cur - 1e-6) return sorted[i];
  return low;
};
const M_RECIPES = [["", "Nothing extra"], ["node", "Node.js"], ["python", "Python"], ["rust", "Rust"], ["file", "My own setup script…"]];

const mach = {
  open: null,
  openId: null,       // immutable container id of open machine (survives renames before lists refresh)
  tab: "overview",
  pending: new Map(), // name -> pending/failed entry while creating or after create failure
  ports: new Map(),   // container id -> { auto, ports: [{ port, host_port, shifted, local, explicit }] }
  portsTimer: null,
  snapshots: new Map(), // machine name -> { loaded: bool, busy: string, items: [{ name, created, size, id }] }
  restoring: new Map(), // machine name -> { oldId, snap, placeholder } while snapshot restore swaps containers
  exporting: new Set(), // machine names currently exporting
  settingsVer: 0,     // increments on save/inspect to rebuild Settings without wiping unsaved edits
  deleting: new Map(), // container id -> name awaiting removal confirmation from lists
  shareStarting: new Set(), // "${machineId}:${hostPort}" while a machine port share is starting
  closeMenu: null,    // cleanup hook for currently open row/detail menu
  ssh: { enabled: false, hasCode: true, editors: ["code"] },
  pickCb: null,       // { kind, fn } waiting on native folder/file/script picker
  info: {
    user: WIN ? "root" : "user",
    uid: null,
    hostHome: WIN ? "/root" : LINUX ? "/home/user" : "/Users/user",
    ownHome: WIN ? "/root" : LINUX ? "/var/home/user" : "/home/user",
    hostDir: WIN ? "" : LINUX ? "/home" : "/Users",
    diskPath: "",
    wsl: false,
    arch: WIN || LINUX ? "amd64" : "arm64",
    cpus: 8,
    memMb: 8192,
    diskMb: 65536,
  },
};

const mComputer = () => (WIN ? "PC" : LINUX ? "computer" : "Mac");
const mFileApp = () => (WIN ? "Explorer" : LINUX ? "Files" : "Finder");
const mIsIntelHost = () => mach.info.arch !== "arm64";
const mShQuote = (s) => {
  const str = String(s);
  if (/^[A-Za-z0-9_./:@=+-]+$/.test(str)) return str;
  return WIN ? `'${str.replace(/'/g, "''")}'` : `'${str.replace(/'/g, "'\\''")}'`;
};
const mIsValidName = (n) => typeof n === "string" && n.length <= 64 && /^[A-Za-z0-9][A-Za-z0-9-]*$/.test(n);
const mIsGenuineMachine = (c) => {
  const lbl = c?.Labels?.["dev.kiri.machine"];
  return mIsValidName(lbl) && cname(c) === `machine-${lbl}`;
};
const mHave = () => ({
  cpu: Math.max(1, Number(mach.info.cpus) || Number(ui.vmCpus) || 8),
  mem: Math.max(256, Number(mach.info.memMb) || Number(ui.mem?.ceiling) || 8192),
  disk: Math.max(1024, Number(mach.info.diskMb) || 65536),
});
const mVerOf = (k, tag) => {
  const list = M_VERS[k] || M_VERS.ubuntu;
  const v = list.find((x) => x[0] === tag) || list[0];
  const intelHost = mIsIntelHost();
  const z = (!intelHost && v[2]) || v[3];
  return { tag: v[0], label: v[1], mb: z[0], disk: z[1], until: v[4], note: v[5], intel: !intelHost && !v[2] };
};
const mMbSay = (n) => `${n < 10 ? n.toFixed(1).replace(".0", "") : Math.round(n)} MB`;
const mOnDisk = (v) => (v.disk ? `${v.disk} MB` : "—");
const mMemSay = (mb) => (mb >= 1024 ? `${+(mb / 1024).toFixed(2)} GB` : `${Math.round(mb)} MB`);
const mMemFlag = (mb) => (mb % 1024 ? `${Math.round(mb)}m` : `${mb / 1024}g`);
const mShellCmd = (m) => `kiri machine shell ${mShQuote(m.name)}`;

const mValidCacheSeg = (s) => /^[a-z0-9]+(?:(?:\.|_|__|-+)[a-z0-9]+)*$/.test(s);
const mHexEncodeAscii = (s) => Array.from(s, (ch) => ch.charCodeAt(0).toString(16).padStart(2, "0")).join("");
const mHexDecodeAscii = (hex) => {
  if (!hex || hex.length % 2 !== 0 || !/^[0-9a-f]+$/i.test(hex)) return "";
  let out = "";
  for (let i = 0; i < hex.length; i += 2) out += String.fromCharCode(parseInt(hex.slice(i, i + 2), 16));
  return /^[0-9a-f:.]+$/i.test(out) ? out : "";
};

const mDisplayImage = (image, distro) => {
  const s = String(image || "");
  if (s.startsWith("kiri-machine-distro/")) {
    const rest = s.slice("kiri-machine-distro/".length);
    let body = "";
    if (rest.startsWith("native/")) body = rest.slice("native/".length);
    else if (rest.startsWith("arch/")) {
      const slash = rest.indexOf("/", 5);
      if (slash > 5) body = rest.slice(slash + 1);
    }
    if (body) {
      if (body.startsWith("r/")) return body.slice(2);
      if (body.startsWith("p/")) {
        const afterP = body.slice(2);
        const s1 = afterP.indexOf("/");
        const s2 = s1 > 0 ? afterP.indexOf("/", s1 + 1) : -1;
        if (s1 > 0 && s2 > s1 + 1) {
          return `${afterP.slice(s1 + 1, s2)}:${afterP.slice(0, s1)}/${afterP.slice(s2 + 1)}`;
        }
      }
      if (body.startsWith("v6/")) {
        const afterV6 = body.slice(3);
        const s1 = afterV6.indexOf("/");
        const ip = s1 > 0 ? mHexDecodeAscii(afterV6.slice(0, s1)) : "";
        if (ip) return `[${ip}]/${afterV6.slice(s1 + 1)}`;
      }
      if (body.startsWith("p6/")) {
        const afterP6 = body.slice(3);
        const s1 = afterP6.indexOf("/");
        const s2 = s1 > 0 ? afterP6.indexOf("/", s1 + 1) : -1;
        const ip = s1 > 0 && s2 > s1 + 1 ? mHexDecodeAscii(afterP6.slice(s1 + 1, s2)) : "";
        if (ip) return `[${ip}]:${afterP6.slice(0, s1)}/${afterP6.slice(s2 + 1)}`;
      }
    }
    // Legacy format fallback (`kiri-machine-distro/[arch-<arch>/]<repo>:<tag>`).
    return rest.replace(/^arch-[^/]+\//, "");
  }
  if (s.startsWith("kiri-machine-base/")) {
    const tag = s.slice(s.lastIndexOf(":") + 1);
    const label = distro && distro !== "custom" && mHasOwn(M_DIST, distro) ? mNameOf(distro) : "";
    if (tag.startsWith("imported-")) return label ? `${label} (imported)` : "Imported rootfs";
    if (tag.startsWith("restore-")) return label ? `${label} (restored)` : "Restored snapshot";
    if (tag.startsWith("clone-")) return label ? `${label} (cloned)` : "Cloned machine";
    return label || "Custom image";
  }
  return s;
};

const mDistroCacheRef = (ref, arch) => {
  const s = String(ref || "").trim();
  if (!s || s.includes("@") || s.startsWith("sha256:") || /^(?:kiri-machine-distro|kiri-machine-base|kiri-machine-snap)\//.test(s)) return "";
  const i = s.lastIndexOf(":");
  const hasTag = i > s.lastIndexOf("/");
  const fromImage = hasTag ? s.slice(0, i) : s;
  const tag = hasTag ? s.slice(i + 1) : "latest";
  if (!fromImage || !tag || /[A-Z\s]/.test(fromImage)) return "";
  const a = arch ? String(arch).replace(/^linux\//, "").toLowerCase() : "";
  if (a && !mValidCacheSeg(a)) return "";
  const scope = a ? `arch/${a}` : "native";
  const parts = fromImage.split("/");
  const first = parts[0], rest = parts.slice(1);
  if (!rest.every(mValidCacheSeg)) return "";
  let encoded = "";
  if (first.startsWith("[")) {
    const close = first.indexOf("]");
    if (close <= 1 || !rest.length) return "";
    const ip = first.slice(1, close), after = first.slice(close + 1);
    if (!/^[0-9a-f:.]+$/i.test(ip) || !ip.includes(":")) return "";
    const hex = mHexEncodeAscii(ip);
    if (!after) {
      encoded = `v6/${hex}/${rest.join("/")}`;
    } else if (/^:[0-9]{1,5}$/.test(after)) {
      encoded = `p6/${after.slice(1)}/${hex}/${rest.join("/")}`;
    } else {
      return "";
    }
  } else {
    const colon = first.indexOf(":");
    if (colon >= 0) {
      const host = first.slice(0, colon), port = first.slice(colon + 1);
      if (!rest.length || !mValidCacheSeg(host) || !/^[0-9]{1,5}$/.test(port)) return "";
      encoded = `p/${port}/${host}/${rest.join("/")}`;
    } else {
      if (!mValidCacheSeg(first)) return "";
      encoded = rest.length ? `r/${first}/${rest.join("/")}` : `r/${first}`;
    }
  }
  return `kiri-machine-distro/${scope}/${encoded}:${tag}`;
};

const mLegacyDistroCacheRef = (ref, arch) => {
  const s = String(ref || "").trim();
  if (!s || s.includes("@") || s.startsWith("sha256:")) return "";
  const i = s.lastIndexOf(":");
  const hasTag = i > s.lastIndexOf("/");
  const repo = (hasTag ? s.slice(0, i) : s)
    .split("/")
    .map((seg) => seg.toLowerCase().replace(/[^a-z0-9._-]+/g, "-").replace(/^[^a-z0-9]+|[^a-z0-9]+$/g, ""))
    .filter(Boolean)
    .join("/");
  const tag = hasTag ? s.slice(i + 1) : "latest";
  if (!repo || !tag) return "";
  const a = arch ? String(arch).replace(/^linux\//, "").toLowerCase().replace(/[^a-z0-9._-]+/g, "-").replace(/^-+|-+$/g, "") : "";
  return `kiri-machine-distro/${a ? `arch-${a}/` : ""}${repo}:${tag}`;
};

const mHasCachedImage = (ref, arch) => {
  const imgs = ui.allImages || ui.images || [];
  const cacheRef = mDistroCacheRef(ref, arch);
  const legacyRef = mLegacyDistroCacheRef(ref, arch);
  return imgs.some((x) => {
    const tags = x.RepoTags || [];
    return (cacheRef && tags.includes(cacheRef)) || (legacyRef && tags.includes(legacyRef)) || tags.includes(ref);
  });
};

function mInferDistro(image, label) {
  if (label && (mHasOwn(M_DIST, label) || label === "custom")) return label;
  const low = mDisplayImage(image).toLowerCase();
  if (low.startsWith("ubuntu")) return "ubuntu";
  if (low.startsWith("debian")) return "debian";
  if (low.startsWith("alpine")) return "alpine";
  if (low.startsWith("fedora")) return "fedora";
  if (low.startsWith("archlinux") || low.startsWith("arch:")) return "arch";
  if (low.startsWith("rockylinux") || low.startsWith("rocky:")) return "rocky";
  if (low.includes("opensuse")) return "opensuse";
  return "custom";
}

function mClassifyStartErr(msg, name) {
  const low = String(msg || "").toLowerCase();
  if (low.includes("no space") || low.includes("disk full") || low.includes("enospc")) {
    return { s: "Disk full", what: `${name} couldn't start: disk full`, why: String(msg), kind: "space" };
  }
  if (low.includes("port is already allocated") || low.includes("address already in use") || low.includes("bind for ")) {
    return { s: "Start failed", what: `${name} couldn't start`, why: String(msg), kind: "other" };
  }
  if (
    low.includes("mount source") ||
    low.includes("invalid mount config") ||
    low.includes("bind source path does not exist") ||
    low.includes("drive isn't connected") ||
    low.includes("not connected") ||
    low.includes("folder isn't available") ||
    (low.includes("no such file") && (low.includes("mount") || low.includes("bind") || low.includes("volume") || low.includes("folder")))
  ) {
    return { s: "Drive not connected", what: `${name}'s folder isn't available`, why: String(msg), kind: "drive" };
  }
  return { s: "Start failed", what: `${name} couldn't start`, why: String(msg), kind: "other" };
}

function mExtraTarget(drive) {
  const leaf = String(drive || "").split(/[\\/]/).filter(Boolean).pop() || "";
  const clean = leaf.replace(/[^A-Za-z0-9._-]/g, "");
  return !clean || clean === "." || clean === ".." ? "/mnt/extra" : `/mnt/${clean}`;
}

function mFromContainer(c) {
  const L = c.Labels || {};
  const name = L["dev.kiri.machine"] || cname(c).replace(/^machine-/, "");
  const distro = mInferDistro(c.Image, L["dev.kiri.machine.distro"]);
  const homeLbl = L["dev.kiri.machine.home"] || (WIN ? "local" : "host");
  const home = homeLbl === "host" || homeLbl === "local" ? homeLbl : "folder";
  const folder = home === "folder" ? homeLbl : "";
  const drive = L["dev.kiri.machine.folder"] || "";
  const systemd = L["dev.kiri.machine.systemd"] === "1";
  const docker = L["dev.kiri.machine.docker"] === "1";
  const sshAgent = L["dev.kiri.machine.ssh_agent"] === "1";
  const hostBridge = L["dev.kiri.machine.host_bridge"] === "1";
  let mounts = [];
  if (L["dev.kiri.machine.mounts"]) {
    try {
      const parsed = JSON.parse(L["dev.kiri.machine.mounts"]);
      if (Array.isArray(parsed)) {
        mounts = parsed
          .filter((x) => x && typeof x.source === "string" && typeof x.target === "string")
          .map((x) => ({ source: x.source, target: x.target, ro: !!x.ro }));
      }
    } catch {}
  }
  const intel = L["dev.kiri.machine.arch"] === "amd64";
  const autoports = L["dev.kiri.machine.autoports"] !== "off";
  const pending = mach.pending.get(name);
  const info = ui.detail?.id === c.Id ? ui.detail.info : null;
  const hc = info?.HostConfig || {};
  const cpus = hc.NanoCpus ? +(hc.NanoCpus / 1e9).toFixed(2) : "";
  const memmb = hc.Memory ? Math.round(hc.Memory / (1024 * 1024)) : "";
  const storagembLbl = Number(L["dev.kiri.machine.storage"] || 0);
  const storagemb = storagembLbl > 0 ? Math.round(storagembLbl) : "";
  const auto = hc.RestartPolicy?.Name ? hc.RestartPolicy.Name !== "no" : true;
  const nets = info?.NetworkSettings?.Networks || {};
  const ip = Object.values(nets).find((n) => n?.IPAddress)?.IPAddress || "";
  const acting = ui.acting.get(c.Id);
  const deleting = mach.deleting.has(c.Id);
  const restoringEntry = mach.restoring.get(name);
  const restoringBusy = restoringEntry ? (restoringEntry.label || `Restoring ${restoringEntry.snap}…`) : "";
  const busy = pending?.busy
    || restoringBusy
    || (deleting
      ? (c.State === "running" || c.State === "paused" || c.State === "restarting" ? "Stopping…" : "Deleting…")
      : acting ? ({ start: "Starting…", stop: "Stopping…", restart: "Restarting…", remove: "Deleting…" }[acting.action] || "Working…")
      : (c.State !== "running" && c.State !== "paused" && ui.starting.has(c.Id) ? "Starting…" : ""));
  const startErr = ui.startErr[c.Id];
  const fail = pending?.fail || (startErr ? mClassifyStartErr(startErr, name) : null);
  const setupWarn = fail?.kind === "setup" && c.State === "running";
  // SizeRootFs already includes SizeRw when reported by Docker.
  const disk = Number(c.SizeRootFs || c.SizeRw || 0);
  const stats = ui.detail?.id === c.Id && ui.detail.stats?.length ? ui.detail.stats[ui.detail.stats.length - 1] : null;
  return {
    id: c.Id,
    container: c,
    cname: cname(c),
    name,
    distro,
    image: mDisplayImage(c.Image || "", distro),
    state: c.State === "running" ? "running" : fail ? "failed" : "stopped",
    status: c.Status || (c.State === "running" ? "Running" : "Stopped"),
    busy,
    pull: pending?.pull ?? null,
    fail,
    setupWarn,
    home,
    folder,
    drive,
    systemd,
    docker,
    sshAgent,
    hostBridge,
    mounts,
    intel,
    autoports,
    cpus,
    memmb,
    storagemb,
    auto,
    ip,
    disk,
    cpu: stats ? stats.cpu : null,
    mem: stats ? stats.mem : null,
    info,
    icon: c.icon,
    createReq: pending?.createReq || null,
  };
}

function mAll() {
  const hiddenRbIds = new Set();
  for (const r of mach.restoring.values()) {
    if (r?.oldId) hiddenRbIds.add(r.oldId);
  }
  const real = ui.containers
    .filter((c) => mIsGenuineMachine(c) && !(hiddenRbIds.has(c.Id) && cname(c).startsWith("machine-rb-")))
    .map(mFromContainer);
  const seen = new Set(real.map((m) => m.name));
  const extra = [];
  for (const [name, p] of mach.pending) {
    if (!seen.has(name)) extra.push(p);
  }
  for (const [name, r] of mach.restoring) {
    if (!seen.has(name) && r?.placeholder) extra.push(r.placeholder);
  }
  return [...extra, ...real];
}

function machinesCount() {
  return mAll().length;
}

const mFind = (name) => mAll().find((m) => m.name === name);
const mFindTarget = (id, name) => {
  const all = mAll();
  if (id) {
    const byId = all.find((m) => m.id === id);
    if (byId) return byId;
  }
  return all.find((m) => m.name === name) || null;
};
const mFindOpen = () => {
  const all = mAll();
  if (mach.open && mach.restoring.has(mach.open)) {
    const byName = all.find((m) => m.name === mach.open);
    if (byName) return byName;
    return mach.restoring.get(mach.open)?.placeholder || null;
  }
  if (mach.openId) {
    const byId = all.find((m) => m.id === mach.openId);
    if (byId) {
      mach.open = byId.name;
      return byId;
    }
  }
  return all.find((m) => m.name === mach.open) || null;
};
const mTile = (m) => (mHasOwn(M_LOGO, m.distro) ? tile(M_LOGO[m.distro]) : tile(m.icon || null, "computer"));
// Guest path inside the machine (used for Files, Finder reveal, VS Code remote folder).
const mGuestHome = (m) => (m.home === "host" && !WIN ? mach.info.hostHome : mach.info.ownHome);
// Human-readable home path shown in Overview and Settings (host source for custom folder).
const mHomeOf = (m) => (m.home === "folder" ? m.folder : mGuestHome(m));
const mBadName = (n, allow = "") => {
  if (!n) return "Give it a name.";
  if (n.length > 64) return "Use 64 characters or fewer.";
  if (!/^[A-Za-z0-9][A-Za-z0-9-]*$/.test(n)) return "Use letters, numbers and dashes only.";
  if (n !== allow && mFind(n)) return `There is already a machine called ${n}.`;
  return "";
};
const mFreeName = (base) => {
  let n = base, i = 2;
  while (mFind(n)) n = `${base}-${i++}`;
  return n;
};

const mStateText = (m) => (m.busy ? m.busy : m.fail ? m.fail.s : m.status || (m.state === "running" ? "Running" : "Stopped"));
const mPill = (m) => `<span class="pill ${m.busy ? "busy" : m.fail ? "exited bad mbad" : m.state === "running" ? "running" : "exited"}">${esc(mStateText(m))}</span>`;
const mChips = (m) =>
  (m.systemd ? `<span class="mchip" title="Boots systemd, so systemctl and services work">systemd</span>` : "") +
  (m.docker ? `<span class="mchip" title="Mounts host Docker socket at /var/run/docker.sock">docker</span>` : "") +
  (m.sshAgent ? `<span class="mchip" title="Host SSH agent forwarding enabled">ssh-agent</span>` : "") +
  (m.mounts?.length ? `<span class="mchip" title="Extra host folder mounts">${m.mounts.length} ${m.mounts.length === 1 ? "mount" : "mounts"}</span>` : "") +
  (m.home === "host" && !WIN ? `<span class="mchip danger" title="Your ${mComputer()}'s home folder is shared live here">host home</span>` : "") +
  (m.home === "local" ? `<span class="mchip" title="Home folder on the machine's own disk; upper and lower case are different files">own home</span>` : "") +
  (m.home === "folder" && m.folder ? `<span class="mchip" title="Home folder: ${esc(m.folder)}">${esc(m.folder)}</span>` : "") +
  (m.intel ? `<span class="mchip">Intel</span>` : "") +
  (m.cpus || m.memmb || m.storagemb ? `<span class="mchip" title="Limits">${[m.cpus && `${m.cpus} CPU`, m.memmb && mMemSay(m.memmb), m.storagemb && `${mMemSay(m.storagemb)} disk`].filter(Boolean).join(", ")}</span>` : "");

function mShareMatchesMachine(s, idOrName, cnameStr) {
  if (s.machineId && idOrName) return s.machineId === idOrName;
  return !!cnameStr && s.source === cnameStr;
}

function mShareForPort(mOrCname, port) {
  if (typeof sh === "undefined" || !sh?.items || !port) return null;
  const id = typeof mOrCname === "object" ? mOrCname?.id : "";
  const cnameStr = typeof mOrCname === "object" ? mOrCname?.cname : mOrCname;
  const wantPort = Number(port);
  const wantStr = String(port);
  for (const s of sh.items.values()) {
    if (s.state === "ended" || s.state === "paused" || s.paused) continue;
    if (!mShareMatchesMachine(s, id, cnameStr)) continue;
    if (s.machinePort) {
      if (Number(s.machinePort) === wantPort) return s;
      continue;
    }
    const m = /:(\d+)\)?$/.exec(String(s.target || ""));
    if (m && m[1] === wantStr) return s;
  }
  return null;
}

function mOrphanShares(m, activeHostPorts) {
  if (typeof sh === "undefined" || !sh?.items || !m) return [];
  const out = [];
  for (const s of sh.items.values()) {
    if (s.state === "ended" || s.state === "paused" || s.paused) continue;
    if (!mShareMatchesMachine(s, m.id, m.cname)) continue;
    const mMatch = /:(\d+)\)?$/.exec(String(s.target || ""));
    const hp = Number(s.machinePort || (mMatch ? mMatch[1] : 0));
    if (!hp || !activeHostPorts.has(hp)) out.push({ share: s, port: hp });
  }
  return out;
}

function mShareStart(m, port, guestPort) {
  if (!m?.id || !port) return;
  const key = m.cname || `machine-${m.name}`;
  const portKey = `${m.id}:${port}`;
  if (mach.shareStarting.has(portKey)) return;
  if (typeof sh !== "undefined" && !sh.account?.signedIn) {
    sh.pending = key;
    sh.pendingOpts.set(key, { machineId: m.id, port, ...(guestPort ? { guestPort } : {}), label: m.name });
    if (typeof shSignin === "function") shSignin();
    return;
  }
  mach.shareStarting.add(portKey);
  if (typeof sh !== "undefined") {
    sh.starting.add(key);
    sh.reveal.add(key);
  }
  send("machineshare", { name: key, value: { id: m.id, port, ...(guestPort ? { guestPort } : {}), label: m.name } });
  render();
}

function mPortsList(m) {
  if (!m.container) return [];
  const out = [], seen = new Set();
  const webSet = new Set([80, 443, 3000, 3001, 4000, 4173, 5000, 5173, 8000, 8080, 8081, 8443, 8888, 9000]);
  const mp = mach.ports.get(m.id);
  if (mp && Array.isArray(mp.ports)) {
    for (const p of mp.ports) {
      const port = Number(p.port);
      if (!port || seen.has(port)) continue;
      seen.add(port);
      out.push({
        port,
        proto: "tcp",
        to: p.host_port ? Number(p.host_port) : null,
        shifted: !!p.shifted,
        local: !!p.local,
        explicit: !!p.explicit,
        shareable: p.shareable !== false,
        web: !p.local && webSet.has(port),
      });
    }
  }
  for (const p of m.container.Ports || []) {
    if (!p.PrivatePort || seen.has(p.PrivatePort)) continue;
    seen.add(p.PrivatePort);
    const shareable = !p.IP || p.IP === "127.0.0.1";
    out.push({ port: p.PrivatePort, proto: p.Type || "tcp", to: p.PublicPort || null, shifted: false, local: false, explicit: true, shareable, web: webSet.has(p.PrivatePort) });
  }
  const l = ui.listening?.get?.(m.id);
  if (Array.isArray(l)) {
    for (const item of l) {
      const port = Number(item.container_port ?? item);
      if (!port || seen.has(port)) continue;
      seen.add(port);
      out.push({ port, proto: "tcp", to: null, shifted: false, local: false, explicit: false, shareable: true, web: webSet.has(port) });
    }
  }
  return out.sort((a, b) => a.port - b.port);
}

LISTS.machines = {
  all: mAll,
  key: (m) => m.id || `pending:${m.name}`,
  name: (m) => m.name,
  hit: (m) => match(m.name, m.image, mHasOwn(M_DIST, m.distro) ? M_DIST[m.distro][0] : ""),
  noun: "machines",
  can: (m) => !m.busy,
  state: (m) => (m.fail ? "failed" : m.state === "running" || m.busy ? "running" : "stopped"),
  tabs: [["running", "Running", "moss"], ["stopped", "Stopped", ""], ["failed", "Failed", "red", true]],
  remove: (m) => mRemoveNow(m),
  bulk: [
    ["Start", "play", "", (m) => m.state !== "running" && !!m.id, (m) => mAct("start", m)],
    ["Stop", "stop", "", (m) => m.state === "running" && !!m.id, (m) => mAct("stop", m)],
    ["Delete", "trash", "danger", () => true],
  ],
  primary: () => `<button class="btn primary" data-m="new"><svg viewBox="0 0 256 256" aria-hidden="true"><path d="M224 128a8 8 0 0 1-8 8h-80v80a8 8 0 0 1-16 0v-80H40a8 8 0 0 1 0-16h80V40a8 8 0 0 1 16 0v80h80a8 8 0 0 1 8 8Z"/></svg><span class="hlbl">New machine</span></button>`,
};

const M_SORT = {
  name: (m) => m.name,
  image: (m) => m.image,
  state: (m) => (m.fail ? 2 : m.state === "running" ? 0 : 1),
  cpu: (m) => (m.state === "running" && m.cpu != null ? m.cpu : -1),
  mem: (m) => (m.state === "running" && m.mem != null ? m.mem : -1),
  disk: (m) => m.disk || 0,
};

function mActs(m) {
  if (m.busy) return `<span class="hspin mspin"></span>`;
  const a = (k) => `data-m="${k}" data-n="${esc(m.name)}"${m.id ? ` data-id="${esc(m.id)}"` : ""}`;
  const runBtns = m.state === "running"
    ? ibtn("shell", "Open a shell", a("shell")) + ibtn("restart", "Restart", a("restart")) + ibtn("stop", "Stop", a("stop"), "halt")
    : ibtn("shell", "Start it to open a shell", "disabled", "ghost") + ibtn("restart", "Start it to restart it", "disabled", "ghost") + (m.id || m.fail ? ibtn("play", "Start", a("start"), "go") : "");
  return runBtns + ibtn("trash", "Delete", a("delete"), "danger") + `<button class="btn more" ${a("menu")} aria-label="More for ${esc(m.name)}" aria-haspopup="menu">⋯</button>`;
}

function mSweepDeleting() {
  if (!mach.deleting.size) return;
  const liveIds = new Set(ui.containers.map((c) => c.Id));
  for (const [id, name] of [...mach.deleting]) {
    if (!liveIds.has(id)) {
      mach.deleting.delete(id);
      toast("ok", `${name} deleted`);
    }
  }
}

function renderMachines() {
  const nMach = $("n-machines");
  if (nMach) nMach.textContent = machinesCount() || "";
  mSweepDeleting();
  if (mach.open || mach.openId) {
    const m = mFindOpen();
    if (m) return machineDetail(m);
    machClose();
    return render();
  }
  const all = mAll();
  if (!all.length) return machinesEmpty();
  const items = sortBy(listed("machines"), "machines", M_SORT);
  if (!items.length) return noMatch();
  table(
    [
      ["Name", "", "name", { share: 2.3 }],
      ["Setup", "mwide", "", { share: 2.35 }],
      ["State", "", "state", { share: 2.1 }],
      ["CPU", "r", "cpu", { share: 0.8 }],
      ["Memory", "r", "mem", { share: 0.9 }],
      ["Disk", "r mwide", "disk", { share: 0.9 }],
    ],
    items.map((m) => `<tr class="row${chosen("machines", m)}" data-key="${esc(m.name)}" data-mrow="${esc(m.name)}"${pickAt("machines", m)}>
      ${pickCell("machines", m)}<td><div class="name">${mTile(m)}<div title="${esc(m.name)} · ${esc(m.image)}"><span class="link">${esc(m.name)}</span><small class="msub">${esc(m.image)}</small></div></div></td>
      <td class="mwide"><span class="mimg">${mChips(m) || '<span class="muted">Standard</span>'}</span></td>
      <td>${m.pull != null ? `<div class="mprog"><span>${esc(m.busy)}</span><i><b style="width:${m.pull}%"></b></i></div>` : mPill(m)}</td>
      <td class="r num">${m.state === "running" && !m.busy && m.cpu != null ? pct(m.cpu) : '<span class="muted">—</span>'}</td>
      <td class="r num">${m.state === "running" && !m.busy && m.mem != null ? size(m.mem) : '<span class="muted">—</span>'}</td>
      <td class="r num mwide">${m.disk ? size(m.disk) : '<span class="muted">—</span>'}</td>
      <td class="actions"><div class="acts-row">${mActs(m)}</div></td></tr>`),
    "machines"
  );
}

function machinesEmpty() {
  const cards = M_KINDS.map((k) => {
    const sz = k === "custom" ? "" : mMbSay(mVerOf(k).mb);
    return `<button type="button" class="nmf-card" data-m="pick" data-n="${k}" style="${mDistroVars(k)}">
      <span class="nmf-stage"><span class="nmf-logo">${mLogoSvg(k)}</span></span>
      <span class="nmf-meta">
        <span class="nmf-top"><b>${mNameOf(k)}</b><small>${sz}</small></span>
        <span class="nmf-about">${M_ABOUT_SHORT[k]}</span>
      </span>
    </button>`;
  }).join("");
  setHTML($("content"), `<div class="nmf"><div class="nmf-head"><h3>Make your first machine</h3><p>A Linux computer inside Kiri that keeps its files and packages.</p></div><div class="nmf-grid">${cards}</div></div>`);
}

/* ---- Machine detail ---- */
const M_TABS = [["overview", "Overview"], ["logs", "Logs"], ["terminal", "Terminal"], ["files", "Files"], ["ports", "Ports"], ["snapshots", "Snapshots"], ["settings", "Settings"]];
const mTabsFor = (m) => M_TABS.filter(([k]) => k !== "logs" || m.systemd || m.fail || mach.tab === "logs");

function mResetDetail() {
  const wasFull = ui.drawer?.full;
  closeDetail();
  if (ui.drawer && wasFull !== undefined) ui.drawer.full = wasFull;
}

function mStopPortsPoll() {
  if (mach.portsTimer) { clearInterval(mach.portsTimer); mach.portsTimer = null; }
}

function mStartPortsPoll(id) {
  mStopPortsPoll();
  if (!id) return;
  send("machineports", { value: { id } });
  mach.portsTimer = setInterval(() => {
    if (ui.view === "machines" && mach.open && mach.tab === "ports" && !document.hidden) {
      const cur = mFind(mach.open);
      if (cur?.id && cur.state === "running") send("machineports", { value: { id: cur.id } });
    } else {
      mStopPortsPoll();
    }
  }, 3000);
}

function machClose() {
  mStopPortsPoll();
  if (mach.open || mach.openId) {
    mach.open = null;
    mach.openId = null;
    closeDetail();
    const el = $("content"), pane = $("dr-pane");
    if (el) el._mkey = "";
    if (pane) pane._mkey = "";
  }
}

function mBindDetail(m, tab) {
  if (!m.container) {
    mResetDetail();
    return;
  }
  const c = m.container;
  const name = c.Names[0].replace(/^\//, "");
  const execUser = !WIN && mach.info.user && mach.info.user !== "root" ? mach.info.user : "";
  const execUid = !WIN && mach.info.uid != null ? mach.info.uid : null;
  const execHome = mGuestHome(m);
  if (ui.detail?.id !== c.Id) {
    mResetDetail();
    ui.detail = {
      id: c.Id, name, tab, info: null, logsOn: false, follow: true, logNewest: false, logFilter: "", logLevel: "",
      execUser, execUid, execHome,
      files: { path: execHome, entries: null, selected: null, preview: null },
      stats: [],
    };
    logEl.textContent = ""; logEl._shown = 0;
    ui.partial = { false: "", true: "" }; ui.logN = 0;
    statsEl.innerHTML = "";
    send("inspect", { id: c.Id });
    if (c.State === "running") { send("listening", { id: c.Id }); send("machineports", { value: { id: c.Id } }); }
  } else {
    ui.detail.name = name;
    ui.detail.tab = tab;
    ui.detail.execUser = execUser;
    ui.detail.execUid = execUid;
    ui.detail.execHome = execHome;
  }
  const d = ui.detail;
  if (tab === "logs" && !d.logsOn) {
    d.logsOn = true; logEl.textContent = ""; logEl._shown = 0; ui.partial = { false: "", true: "" }; ui.logN = 0;
    send("logs", { id: d.id });
  }
  if (tab === "files" && !d.files.entries && c.State === "running") {
    browse(d.files.path || execHome);
  }
  if (tab === "ports" && c.State === "running") {
    mStartPortsPoll(d.id);
  } else {
    mStopPortsPoll();
  }
  if (tab === "snapshots" && !mach.restoring.has(m.name)) {
    send("machinesnapshots", { value: { action: "list", name: m.name } });
  }
  if (tab === "overview" || tab === "settings") {
    send("inspect", { id: d.id });
    if (tab === "settings") send("machinessh", { value: { action: "status" } });
  }
  watchStats();
}

function openMachine(name, tab = "overview", opts = {}) {
  const m = mFind(name);
  if (!m) return;
  const wantFull = !(opts?.drawer && typeof isSplitView === "function" && isSplitView("machines"));
  if (!wantFull && !ui.drawer.full && mach.open === name && opts?.keepTab) return;
  mach.open = name;
  mach.openId = m.id || null;
  mach.tab = tab;
  mBindDetail(m, tab);
  ui.drawer.full = wantFull;
  const el = $("content"), pane = $("dr-pane");
  if (el) el._mkey = "";
  if (pane) pane._mkey = "";
  render();
  const host = wantFull ? el : pane;
  if (host) host.scrollTop = 0;
  if (tab === "terminal" && m.state === "running") {
    requestAnimationFrame(() => { ctFit(); ct.term?.focus(); });
  }
}

function mRedraw() {
  const el = $("content"), pane = $("dr-pane");
  if (el) el._mkey = "";
  if (pane) pane._mkey = "";
  render();
}

function machineDetail(m, content = $("content"), inDrawer = false) {
  const busy = Boolean(m.busy || mach.restoring.has(m.name));
  const up = m.state === "running" && !busy;
  const a = (k) => `data-m="${k}" data-n="${esc(m.name)}"`;
  if (m.container && ui.detail?.id !== m.id) mBindDetail(m, mach.tab);
  else if (m.container && ui.detail?.id === m.id) ui.detail.name = m.cname;
  else if (!m.container && ui.detail) mResetDetail();
  if (!inDrawer) {
    setHTML($("title"), `<span class="crumb"><button data-m="back">Machines</button><span aria-hidden="true">›</span><span>${esc(m.name)}</span></span>`);
    $("ltabs").hidden = true;
    $("hright").textContent = "";
  }
  const domain = up && m.container ? localUrl(m.container, m.cname) : "";
  const ps = mPortsList(m);
  const webPort = ps.find((p) => p.web && p.to);
  const openUrl = webPort ? portHref({ PublicPort: webPort.to }) : (domain && m.container?.Ports?.length ? domain : "");
  const head = `<div class="dhead"><div class="tile-wrap">${mTile(m)}</div><div class="who"><b>${esc(m.name)}</b></div>${mPill(m)}${domain && up ? localChip(domain) + copyBtn(domain, "address") : ""}${mChips(m)}${inDrawer ? drawerControls() : ""}
    <dl class="dfacts"><div><dt>Image</dt><dd><span class="mono">${esc(m.image)}</span></dd></div><div><dt>User</dt><dd>${esc(mach.info.user)}</dd></div><div><dt>Shell command</dt><dd><span class="mono">${esc(mShellCmd(m))}</span>${copyBtn(mShellCmd(m), "command")}</dd></div></dl></div>
    <div class="dtabs" role="tablist">${mTabsFor(m).map(([k, l]) => `<button ${a("tab")} data-tab="${k}" aria-current="${mach.tab === k}">${l}</button>`).join("")}<span class="spacer"></span><span class="dacts">
    ${busy ? `<span class="hspin mspin"></span>` : (up ? (openUrl ? ibtn("open", `Open ${openUrl}`, `data-open="${esc(openUrl)}"`) : "") + ibtn("restart", "Restart", a("restart")) + ibtn("stop", "Stop", a("stop"), "halt") : m.fail && !m.id ? "" : ibtn("play", "Start", a("start"), "go")) + ibtn("trash", "Delete", a("delete"), "danger")}${btn("⋯", `${a("menu")} title="More" aria-label="More for ${esc(m.name)}" aria-haspopup="menu"`, "more")}</span></div>`;

  const key = `${m.name}|${mach.tab}|${up}|${busy ? "1" : "0"}|${m.fail?.s || ""}|${inDrawer ? "d" : "f"}`;
  let body = content.querySelector("#mbody");
  const sameFrame = body && content._mkey === key;

  if (!sameFrame) {
    content._list = null;
    content.innerHTML = `${head}<div id="mbody"></div>`;
    content._mkey = key;
    body = content.querySelector("#mbody");
  } else {
    morphBefore(content, body, head);
  }

  const failClosed = Boolean(m.fail && !m.setupWarn);
  if ((!up || !m.container || failClosed) && ct.containerId && (ct.containerId === m.id || !m.container)) ctClose(true);

  if (failClosed && mach.tab !== "logs" && mach.tab !== "settings") {
    body.innerHTML = mWhy(m);
    return;
  }
  const warnBanner = m.setupWarn ? mWhy(m) : "";

  if (mach.tab === "overview") {
    const ov = warnBanner + mOverview(m, up);
    if (body.dataset.mtab === "overview" && sameFrame) {
      if (up && statsEl.parentNode !== body) { body.prepend(statsEl); if (!statsEl.childElementCount) drawStats(); }
      else if (!up && statsEl.parentNode === body) statsEl.remove();
      if (ov !== body._ov) { morphAfter(body, up ? statsEl : null, ov); body._ov = ov; }
    } else {
      body.dataset.mtab = "overview";
      body.innerHTML = ov;
      body._ov = ov;
      if (up && m.container) { body.prepend(statsEl); if (!statsEl.childElementCount) drawStats(); }
    }
    watchStats();
  } else if (mach.tab === "logs") {
    if (!m.container) {
      body.innerHTML = `<p class="muted">No logs yet.</p>`;
      return;
    }
    const d = ui.detail;
    const keep = body.dataset.mtab === "logs" && logEl.parentNode === body;
    if (keep) {
      logCount();
    } else {
      body.dataset.mtab = "logs";
      body.innerHTML = logToolbarHtml({ prefix: "log", filter: d.logFilter, level: d.logLevel, follow: d.follow, newest: d.logNewest, sortAttr: "data-logsort", clearAttr: "data-logclear" });
      body.append(logEl);
      logCount();
      $("log-filter").addEventListener("input", (ev) => { d.logFilter = ev.target.value; filterLogs(); });
      $("log-level").addEventListener("change", (ev) => { d.logLevel = ev.target.value; filterLogs(); });
      $("log-follow").addEventListener("change", (ev) => { d.follow = ev.target.checked; if (d.follow) logEl.scrollTop = d.logNewest ? 0 : logEl.scrollHeight; });
      if (d.follow) logEl.scrollTop = d.logNewest ? 0 : logEl.scrollHeight;
    }
  } else if (mach.tab === "terminal") {
    if (!up || !m.container) {
      if (ct.containerId === m.id) ctClose(true);
      body.dataset.mtab = "terminal-off";
      body.innerHTML = mOff(m);
      return;
    }
    const hostWarn = m.home === "host" && !WIN
      ? `<div class="mhost-warn" role="alert">Your ${mComputer()}'s home folder (<code>~</code>) is shared live here. Changing or deleting files in <code>~</code> changes them on your ${mComputer()}.</div>`
      : "";
    const toolbar = `${warnBanner}${hostWarn}<div class="logbar"><span class="muted">Interactive shell in ${esc(m.name)}.</span><span style="flex:1"></span>${btn("Open in Terminal", `data-m="extterm" data-n="${esc(m.name)}"`, "primary")}</div>`;
    const keep = body.dataset.mtab === "terminal" && termEl.parentNode === body && body._warn === (warnBanner + hostWarn);
    if (!keep) {
      body.dataset.mtab = "terminal";
      body._warn = warnBanner + hostWarn;
      body.innerHTML = toolbar;
      body.append(termEl);
    }
    ctEnsure(ui.detail, { login: true });
  } else if (mach.tab === "files") {
    if (!up || !m.container) {
      body.dataset.mtab = "files-off";
      body.innerHTML = mOff(m);
      return;
    }
    if (ui.detail && !ui.detail.files.entries && !ui.detail.files._asked) {
      ui.detail.files._asked = true;
      browse(ui.detail.files.path || mGuestHome(m));
    }
    const fv = warnBanner + filesView(ui.detail);
    if (body.dataset.mtab === "files" && body._fv === fv) return;
    body.dataset.mtab = "files";
    body.innerHTML = fv;
    body._fv = fv;
  } else if (mach.tab === "ports") {
    if (up && m.id && !mach.portsTimer) mStartPortsPoll(m.id);
    const phtml = warnBanner + mPortsTab(m, up);
    if (body.dataset.mtab === "ports" && body._phtml === phtml) return;
    body.dataset.mtab = "ports";
    body._phtml = phtml;
    body.innerHTML = phtml;
  } else if (mach.tab === "snapshots") {
    const sstate = mach.snapshots.get(m.name) || { loaded: false, busy: "", items: [] };
    const snapKey = `${m.name}|${sstate.loaded}|${sstate.busy}|${JSON.stringify(sstate.items)}`;
    if (body.dataset.mtab === "snapshots" && body.dataset.msnap === snapKey && sameFrame && body.querySelector("#msnap-new")) return;
    body.dataset.mtab = "snapshots";
    body.dataset.msnap = snapKey;
    body.dataset.msnapMachine = m.name;
    body.innerHTML = warnBanner + mSnapshotsTab(m, sstate);
  } else if (mach.tab === "settings") {
    const ready = !m.id || !!m.info;
    const sver = `${ready}|${mach.settingsVer}|${m.id || ""}|${m.info ? (m.cpus || "") + ":" + (m.memmb || "") + ":" + (m.storagemb || "") + ":" + m.auto + ":" + (mach.ports.get(m.id)?.auto ?? m.autoports) + ":" + m.name : ""}`;
    if (body.dataset.mtab === "settings" && body.dataset.msver === sver && sameFrame && body.querySelector("#mset")) return;
    body.dataset.mtab = "settings";
    body.dataset.msver = sver;
    body.innerHTML = warnBanner + mSettingsTab(m);
    if (ready) mSettingsReady(m);
  }
}

const mOff = (m) =>
  m.busy
    ? `<div class="empty"><p>${esc(m.busy)}</p></div>`
    : `<div class="empty"><div><svg class="i art" viewBox="0 0 256 256"><path d="${PH.shell}"/></svg><h3>${esc(m.name)} is stopped</h3><p>Its files and packages are kept. Start it to open a shell.</p>${m.id ? `<button class="btn primary" data-m="start" data-n="${esc(m.name)}">Start ${esc(m.name)}</button>` : ""}</div></div>`;

function mOverview(m, up) {
  const row = (k, v) => (v ? `<dt>${k}</dt><dd>${v}</dd>` : "");
  const mono = (x) => `<span class="mono">${esc(x)}</span>`;
  const comp = mComputer();
  const hostHomeDanger = m.home === "host" && !WIN;
  const homeDesc = m.home === "folder"
    ? `A folder you chose on this ${comp}.`
    : m.home === "local"
      ? "On the machine's own disk. Upper and lower case are different files."
      : WIN
        ? "Inside the machine."
        : `Shared with this ${comp}. Deleting files here deletes them on your ${comp}.`;
  const domain = up && m.container ? localUrl(m.container, m.cname) : "";
  const busyText = m.busy || (mach.restoring.has(m.name) ? (mach.restoring.get(m.name)?.label || `Restoring ${mach.restoring.get(m.name)?.snap || ""}…`) : "");
  const progressCard = busyText
    ? `<div class="mprog-card" role="status" aria-live="polite"><div class="mprog-top"><span class="hspin"></span><span>${esc(busyText)}</span>${m.pull != null ? `<span class="mprog-pct">${Math.max(0, Math.min(100, Math.round(m.pull)))}%</span>` : ""}</div><div class="mprog-bar"><div class="mprog-fill${m.pull != null ? "" : " indet"}"${m.pull != null ? ` style="width:${Math.max(2, Math.min(100, Math.round(m.pull)))}%"` : ""}></div></div></div>`
    : "";
  return `${progressCard}<dl class="kv">
    ${row("Image", mono(m.image))}
    ${row("User", WIN ? "root" : `${esc(mach.info.user)}, with sudo and no password`)}
    ${row("Home", `${mono(mHomeOf(m))}<br><span class="${hostHomeDanger ? "mred" : "muted"}">${homeDesc}</span>`)}
    ${m.home === "host" && mach.info.hostDir ? row("Shared folder", `${mono(mach.info.hostDir)}<br><span class="muted">At the same path as on this ${comp}.</span>`) : ""}
    ${m.drive ? row("Extra folder", `${mono(m.drive)} <span class="muted">at ${mono(mExtraTarget(m.drive))}</span>`) : ""}
    ${m.mounts?.length ? row("Extra mounts", m.mounts.map((x) => `${mono(x.source)} <span class="muted">at</span> ${mono(x.target)}${x.ro ? ' <span class="mchip">ro</span>' : ""}`).join("<br>")) : ""}
    ${m.docker ? row("Docker access", `Enabled <span class="muted">(${mono("/var/run/docker.sock")})</span>`) : ""}
    ${m.sshAgent ? row("SSH agent", `Enabled <span class="muted">(host agent forwarded)</span>`) : ""}
    ${row("Starts with", m.systemd ? "systemd, so services and systemctl work" : "A small init, no services")}
    ${up && domain ? row("Domain", mono(domain.replace(/^https?:\/\//, "")) + copyBtn(domain, "domain")) : ""}
    ${up && m.ip ? row("Address", mono(m.ip) + copyBtn(m.ip, "address")) : ""}
    ${m.storagemb ? row("Storage", m.disk ? `${size(m.disk)} of ${mMemSay(m.storagemb)}` : `${mMemSay(m.storagemb)} limit`) : m.disk ? row("Disk used", size(m.disk)) : ""}
    ${row("Open a shell", mono(mShellCmd(m)) + copyBtn(mShellCmd(m), "command"))}
    ${row("Open in editor", mono(`kiri machine code ${mShQuote(m.name)}`) + copyBtn(`kiri machine code ${mShQuote(m.name)}`, "command"))}
    ${row("Run one command", mono(`${mShellCmd(m)} -- uname -a`) + copyBtn(`${mShellCmd(m)} -- uname -a`, "command"))}
  </dl>`;
}

function mPortsTab(m, up) {
  const canShare = shareOn();
  const comp = mComputer();
  const ps = up ? mPortsList(m) : [];
  const activeHostPorts = new Set(ps.map((p) => p.to).filter(Boolean));
  const orphans = canShare ? mOrphanShares(m, activeHostPorts) : [];
  if (!up && !orphans.length) return `<p class="muted">Start ${esc(m.name)} to see what is listening in it.</p>`;
  const auto = mach.ports.get(m.id)?.auto ?? m.autoports;
  if (!ps.length && !orphans.length) {
    return `<div class="empty"><div><h3>Nothing is listening yet</h3><p>${auto
      ? `Start a server in ${esc(m.name)} and it shows up here, and on localhost on this ${comp}.`
      : `Automatic localhost forwarding is off for ${esc(m.name)}. Turn it on in Settings, or publish a port here.`}</p></div></div>`;
  }
  const lead = auto
    ? `Servers in ${esc(m.name)} open on localhost by themselves. Only this ${comp} can reach them until you share one.`
    : `Automatic localhost forwarding is off for ${esc(m.name)}. You can turn it back on in Settings.`;
  const orphanRows = orphans.map(({ share: shItem, port }) => `<tr>
        <td><b class="num">${port || "-"}</b> <span class="muted">stopped</span></td>
        <td><span class="muted">Port not currently forwarded</span></td>
        <td>${shItem.url ? `<span class="mono">${esc(shItem.url.replace(/^https?:\/\//, ""))}</span>${copyBtn(shItem.url, "link")}` : '<span class="muted">Active</span>'}</td>
        <td class="r"><span class="mbtns">${btn("Stop sharing", `data-m="shareport" data-n="${esc(m.name)}" data-sid="${esc(String(shItem.id))}"`)}</span></td>
      </tr>`).join("");
  return `<p class="mlead">${lead}</p>
    <table class="files mtab"><thead><tr><th>In the machine</th><th>On this ${comp}</th>${canShare ? "<th>Public link</th>" : ""}<th class="r">Actions</th></tr></thead><tbody>${ps.map((p) => {
      const shItem = canShare ? mShareForPort(m, p.to || p.port) : null;
      const shiftNote = p.shifted && p.to ? `<small class="mnotes">${p.port} is already used on this ${comp}, so it opens on ${p.to}.</small>` : "";
      const hostCell = p.local
        ? `<span class="muted">Not reachable. It listens inside the machine only.</span>`
        : p.to
          ? `<span class="mono">localhost:${p.to}</span>${copyBtn(`localhost:${p.to}`, "address")}${shiftNote}`
          : `<span class="muted">Not published on localhost</span>`;
      const starting = !!(p.to && m.id && mach.shareStarting.has(`${m.id}:${p.to}`));
      const shareCell = canShare
        ? `<td>${shItem?.state === "connecting" || (!shItem && starting) ? '<span class="hspin"></span>' : shItem?.url ? `<span class="mono">${esc(shItem.url.replace(/^https?:\/\//, ""))}</span>${copyBtn(shItem.url, "link")}` : '<span class="muted">Off</span>'}</td>`
        : "";
      const openB = p.to && p.web ? btn("Open", `data-open="${portHref({ PublicPort: p.to })}"`) : "";
      const pubB = !p.local && !p.to && m.id ? btn("Publish", `data-m="pubport" data-n="${esc(m.name)}" data-p="${p.port}"`) : "";
      const shareB = canShare && p.to && (shItem || p.shareable !== false) ? btn(shItem ? "Stop sharing" : "Share", `data-m="shareport" data-n="${esc(m.name)}" data-p="${p.to}" data-gp="${p.port}"${!shItem && starting ? " disabled" : ""}`) : "";
      return `<tr>
        <td><b class="num">${p.port}</b> <span class="muted">${esc(p.proto)}</span></td>
        <td>${hostCell}</td>
        ${shareCell}
        <td class="r"><span class="mbtns">${openB}${pubB}${shareB}</span></td>
      </tr>`;
    }).join("")}${orphanRows}</tbody></table>`;
}

function mSnapValid(n) {
  return typeof n === "string" && n.length > 0 && n.length <= 64 && /^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(n);
}

function mSnapAge(ts) {
  if (!ts) return "-";
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - Number(ts));
  if (diff < 60) return "Just now";
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
  return `${Math.floor(diff / 86400)}d ago`;
}

function mSnapshotsTab(m, sstate) {
  if (!m.id) return `<p class="muted">Snapshots are available once the machine is created.</p>`;
  const comp = mComputer();
  const lead = m.home === "folder"
    ? `Snapshots capture this machine's root filesystem and installed packages. Your chosen home folder (${esc(m.folder)}) is untouched.`
    : m.home === "host" && !WIN
      ? `Snapshots capture this machine's root filesystem and installed packages. Your ${comp}'s shared home folder is untouched.`
      : `Snapshots capture this machine's root filesystem, installed packages, and home folder so you can roll back in seconds.`;
  const busy = !!sstate.busy;
  const bar = `<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;margin-bottom:14px">
    <p class="mlead" style="margin:0">${lead}</p>
    <button type="button" class="btn primary" id="msnap-new" data-m="snapnew" data-n="${esc(m.name)}" style="flex:none"${busy ? " disabled" : ""}>${busy ? esc(sstate.busy) : "New snapshot"}</button>
  </div>`;
  if (!sstate.loaded) {
    return `${bar}<p class="muted">Loading snapshots…</p>`;
  }
  if (!sstate.items.length) {
    return `${bar}<div class="empty"><div><h3>No snapshots yet</h3><p>Take a snapshot before upgrading packages or trying changes so you can roll back cleanly.</p></div></div>`;
  }
  const rows = sstate.items.map((s) => `<tr>
    <td><b class="mono">${esc(s.name)}</b></td>
    <td>${esc(mSnapAge(s.created))}</td>
    <td class="num">${s.size ? size(s.size) : "-"}</td>
    <td class="r"><span class="mbtns">${ibtn("restart", `Restore ${esc(s.name)}`, `data-m="snaprestore" data-n="${esc(m.name)}" data-snap="${esc(s.name)}"${busy ? " disabled" : ""}`)}${ibtn("trash", `Delete ${esc(s.name)}`, `data-m="snapdelete" data-n="${esc(m.name)}" data-snap="${esc(s.name)}"${busy ? " disabled" : ""}`, "danger")}</span></td>
  </tr>`).join("");
  return `${bar}<table class="files mtab"><thead><tr><th>Snapshot</th><th>Created</th><th>Size</th><th class="r">Actions</th></tr></thead><tbody>${rows}</tbody></table>`;
}

function mSnapCreateDialog(m) {
  if (!m?.id) return;
  const sstate = mach.snapshots.get(m.name);
  if (sstate?.busy) return;
  const prevSnapScrim = document.querySelector(".msnap-scrim");
  if (prevSnapScrim) (prevSnapScrim._close ? prevSnapScrim._close() : prevSnapScrim.remove());
  const comp = mComputer();
  const desc = m.home === "folder"
    ? `Captures ${esc(m.name)}'s root filesystem and installed packages. Your chosen home folder is untouched.`
    : m.home === "host" && !WIN
      ? `Captures ${esc(m.name)}'s root filesystem and installed packages. Your ${comp}'s shared home folder is untouched.`
      : `Captures ${esc(m.name)}'s root filesystem, installed packages, and home folder so you can roll back in seconds.`;
  const scrim = document.createElement("div");
  scrim.className = "scrim msnap-scrim";
  scrim.innerHTML = `<form id="msnap-form" class="dialog" role="dialog" aria-modal="true" aria-labelledby="msnap-t">
    <h3 id="msnap-t">New snapshot</h3>
    <p class="mlead">${desc}</p>
    <div class="mset"><label for="msnap-name">Snapshot name</label><div><input class="field" id="msnap-name" placeholder="before-upgrade" autocomplete="off" spellcheck="false"><small id="msnap-err" class="mred"></small></div></div>
    <div class="row-end"><span></span><span><button type="button" class="btn" data-x>Cancel</button> <button type="submit" class="btn primary" id="msnap-create" disabled>Create snapshot</button></span></div>
  </form>`;
  document.body.append(scrim);
  const close = () => { scrim.remove(); document.removeEventListener("keydown", key, true); };
  scrim._close = close;
  const key = (e) => { if (e.key === "Escape") { e.stopPropagation(); close(); } };
  document.addEventListener("keydown", key, true);
  scrim.addEventListener("click", (e) => { if (e.target === scrim || e.target.closest("[data-x]")) close(); });
  const inp = scrim.querySelector("#msnap-name");
  const err = scrim.querySelector("#msnap-err");
  const btnEl = scrim.querySelector("#msnap-create");
  const validate = () => {
    const val = inp.value.trim();
    const bad = !val ? "" : mSnapValid(val) ? "" : "Start with a letter or digit; use letters, digits, dots, underscores and dashes.";
    err.textContent = bad;
    btnEl.disabled = !val || !!bad;
  };
  inp.addEventListener("input", validate);
  validate();
  inp.focus();
  scrim.querySelector("form").addEventListener("submit", (e) => {
    e.preventDefault();
    const snap = inp.value.trim();
    if (!mSnapValid(snap)) return;
    close();
    const cur = mach.snapshots.get(m.name) || { loaded: true, busy: "", items: [] };
    cur.busy = "Creating…";
    mach.snapshots.set(m.name, cur);
    send("machinesnapshots", { value: { action: "create", name: m.name, snap } });
    mRedraw();
  });
}

function mSnapRestore(m, snap) {
  if (!m || !snap) return;
  confirmRemove(
    `Restore ${esc(m.name)} to ${esc(snap)}?`,
    `This replaces ${esc(m.name)}'s root filesystem with snapshot <span class="mono">${esc(snap)}</span>. If restoring fails, Kiri attempts to roll back to the previous machine state.`,
    "Restore",
    () => {
      const cur = mach.snapshots.get(m.name) || { loaded: true, busy: "", items: [] };
      cur.busy = "Restoring…";
      mach.snapshots.set(m.name, cur);
      mach.restoring.set(m.name, {
        oldId: m.id,
        snap,
        placeholder: { ...m, busy: `Restoring ${snap}…`, fail: null },
      });
      send("machinesnapshots", { value: { action: "restore", name: m.name, snap } });
      mRedraw();
    }
  );
}

function mSnapDelete(m, snap) {
  if (!m || !snap) return;
  confirmRemove(
    `Delete snapshot ${esc(snap)}?`,
    `Snapshot <span class="mono">${esc(snap)}</span> will be removed from ${esc(m.name)}.`,
    "Delete",
    () => {
      const cur = mach.snapshots.get(m.name) || { loaded: true, busy: "", items: [] };
      cur.busy = "Deleting…";
      mach.snapshots.set(m.name, cur);
      send("machinesnapshots", { value: { action: "delete", name: m.name, snap } });
      mRedraw();
    }
  );
}

function mCloneDialog(m) {
  if (!m?.id) return;
  document.querySelector(".mclone-scrim")?.remove();
  const defName = mFreeName(`${m.name}-copy`);
  const scrim = document.createElement("div");
  scrim.className = "scrim mclone-scrim";
  scrim.innerHTML = `<form class="dialog" role="dialog" aria-modal="true" aria-labelledby="mc-t">
    <h3 id="mc-t">Clone ${esc(m.name)}</h3>
    <p class="mlead">Creates a new machine with a copy of ${esc(m.name)}'s packages and files.</p>
    <div class="mset"><label for="mc-name">New name</label><div><input class="field" id="mc-name" value="${esc(defName)}" autocomplete="off" spellcheck="false"><small id="mc-err" class="mred"></small></div></div>
    <div class="mset"><label for="mc-home">Home folder</label><div><select class="field" id="mc-home"><option value="">Keep same as ${esc(m.name)}</option><option value="local">Own home (inside the machine)</option></select></div></div>
    <div class="row-end"><span></span><span><button type="button" class="btn" data-x>Cancel</button> <button type="submit" class="btn primary" id="mc-go">Clone</button></span></div>
  </form>`;
  document.body.append(scrim);
  const close = () => { scrim.remove(); document.removeEventListener("keydown", key, true); };
  const key = (e) => { if (e.key === "Escape") { e.stopPropagation(); close(); } };
  document.addEventListener("keydown", key, true);
  scrim.addEventListener("click", (e) => { if (e.target === scrim || e.target.closest("[data-x]")) close(); });
  const inp = scrim.querySelector("#mc-name");
  const err = scrim.querySelector("#mc-err");
  const go = scrim.querySelector("#mc-go");
  const check = () => {
    const n = inp.value.trim();
    const bad = mBadName(n);
    err.textContent = bad;
    go.disabled = !!bad;
  };
  inp.addEventListener("input", check);
  check();
  inp.focus();
  inp.select();
  scrim.querySelector("form").addEventListener("submit", (e) => {
    e.preventDefault();
    const name = inp.value.trim();
    if (mBadName(name)) return;
    const home = scrim.querySelector("#mc-home").value;
    close();
    const payload = { src: m.name, name };
    if (home) payload.home = home;
    mach.pending.set(name, {
      id: null,
      container: null,
      cname: `machine-${name}`,
      name,
      distro: m.distro,
      image: m.image,
      state: "stopped",
      status: "Cloning",
      busy: `Cloning ${m.name}…`,
      pull: null,
      fail: null,
      home: home || m.home,
      folder: home ? "" : m.folder,
      drive: m.drive,
      systemd: m.systemd,
      docker: m.docker,
      sshAgent: m.sshAgent,
      mounts: m.mounts || [],
      intel: m.intel,
      cpus: m.cpus,
      memmb: m.memmb,
      storagemb: m.storagemb,
      auto: m.auto,
      ip: "",
      disk: 0,
      cpu: null,
      mem: null,
      createReq: null,
      cloneReq: payload,
    });
    machClose();
    if (ui.view !== "machines") show("machines");
    if (typeof isSplitView === "function" && isSplitView("machines")) openMachine(name, "overview", { drawer: true });
    else render();
    send("machineclone", { value: payload });
  });
}

function mExport(m) {
  if (!m?.id || mach.exporting.has(m.name)) return;
  mPick("save", (path) => {
    if (!path) return;
    mach.exporting.add(m.name);
    toast("ok", `Exporting ${m.name}…`);
    send("machineexport", { value: { name: m.name, path } });
    render();
  }, `${m.name}.tar.gz`);
}

/* ---- Limits control (CPU & Memory steppers + MB/GB unit toggle) ---- */
const mLimShow = (k, v, u) => String(k === "cpu" ? +v.toFixed(2) : u === "GB" ? +(v / 1024).toFixed(2) : Math.round(v));

function mLimBox(k, v, minVal) {
  const have = mHave();
  const cpu = k === "cpu";
  const val = v || have[k];
  const u = cpu ? "" : val < 1024 ? "MB" : "GB";
  const l = cpu ? "Processors" : k === "disk" ? "Storage" : "Memory";
  const minAttr = minVal ? ` data-min="${minVal}"` : "";
  return `<div class="mlim" data-lim="${k}" data-n0="${val}" data-u="${u}"${minAttr}><div class="mstep"><button type="button" data-by="-1" aria-label="Less: ${l}">−</button><input inputmode="decimal" aria-label="${l}" value="${mLimShow(k, val, u)}" autocomplete="off" spellcheck="false"><button type="button" data-by="1" aria-label="More: ${l}">+</button></div>${cpu ? "" : `<div class="munit" role="radiogroup" aria-label="Unit">${["MB", "GB"].map((x) => `<button type="button" role="radio" data-unit="${x}" aria-checked="${x === u}">${x}</button>`).join("")}</div>`}<small role="status"></small></div>`;
}

function mWireLimits(root, changed) {
  const have = mHave();
  const boxes = [...root.querySelectorAll("[data-lim]")];
  for (const b of boxes) {
    const k = b.dataset.lim;
    const inp = b.querySelector("input");
    const note = b.querySelector("small");
    const unit = () => (b.dataset.u === "GB" ? 1024 : 1);
    const low = Number(b.dataset.min) || M_LOW[k];
    const maxV = k === "disk" ? Math.max(have.disk, low) : have[k];
    const what = k === "cpu" ? `${have.cpu} processors` : mMemSay(maxV);
    const say = (bad) => {
      const v = +b.dataset.n0;
      note.textContent = bad || (k === "disk" ? `of ${what}` : v >= maxV ? `All ${what}` : `of ${what}`);
      note.classList.toggle("mred", !!bad);
      b.classList.toggle("bad", !!bad);
      b.querySelector('[data-by="-1"]').disabled = v <= low;
      b.querySelector('[data-by="1"]').disabled = v >= maxV;
      b.querySelectorAll("[data-unit]").forEach((x) => x.setAttribute("aria-checked", x.dataset.unit === b.dataset.u));
    };
    const set = (v) => {
      b.dataset.n0 = Math.min(maxV, Math.max(low, v));
      inp.value = mLimShow(k, +b.dataset.n0, b.dataset.u);
      say();
      changed();
    };
    const by = (d) => {
      if (k === "disk") {
        const next = mDiskStep(+b.dataset.n0, d, low, maxV);
        b.dataset.u = next < 1024 ? "MB" : "GB";
        set(next);
        return;
      }
      const st = k === "cpu" ? 0.5 : (b.dataset.u === "GB" ? 512 : 128);
      const n = +b.dataset.n0 / st;
      set((d > 0 ? Math.floor(n + 1e-6) + 1 : Math.ceil(n - 1e-6) - 1) * st);
    };
    inp.addEventListener("input", () => {
      const t = inp.value.trim().replace(",", ".");
      const v = /^\d*\.?\d+$|^\d+\.$/.test(t) ? parseFloat(t) * (k === "cpu" ? 1 : unit()) : NaN;
      const minMsg = k === "disk" && Number(b.dataset.min) ? `Can't shrink below ${mMemSay(low)}` : `At least ${k === "cpu" ? M_LOW.cpu : mMemSay(low)}`;
      const bad = isNaN(v) ? "Type a number" : v > maxV + 1e-6 ? `Only ${what} available` : v < low - 1e-6 ? minMsg : "";
      if (!bad) b.dataset.n0 = v;
      say(bad);
      changed();
    });
    inp.addEventListener("change", () => {
      const v = parseFloat(inp.value.replace(",", ".")) * (k === "cpu" ? 1 : unit());
      set(isNaN(v) ? +b.dataset.n0 : v);
    });
    inp.addEventListener("keydown", (e) => {
      if (e.key === "ArrowUp" || e.key === "ArrowDown") { e.preventDefault(); by(e.key === "ArrowUp" ? 1 : -1); }
    });
    b.addEventListener("click", (e) => {
      const s = e.target.closest("[data-by]"), x = e.target.closest("[data-unit]");
      if (s) by(+s.dataset.by);
      if (x) { b.dataset.u = x.dataset.unit; inp.value = mLimShow(k, +b.dataset.n0, b.dataset.u); say(); }
    });
    say();
  }
  const box = (k) => boxes.find((b) => b.dataset.lim === k);
  return {
    get: (k) => {
      const b = box(k);
      if (!b) return "";
      const v = +b.dataset.n0;
      if (k === "disk") return Math.round(v);
      return v >= have[k] ? "" : k === "cpu" ? +v.toFixed(2) : Math.round(v);
    },
    bad: () => boxes.some((b) => b.classList.contains("bad")),
  };
}

function mValidateMounts(mounts, opts) {
  const seen = new Set();
  const reserved = new Set(["/", "/proc", "/sys", "/dev", "/run", "/var/run", "/etc"]);
  const occupied = new Set();
  const home = opts?.home || (WIN ? "local" : "host");
  const drive = opts?.drive || "";
  const systemd = !!opts?.systemd;
  const sshKeys = !!opts?.sshKeys;
  const guestHome = home === "host" && !WIN ? mach.info.hostHome : mach.info.ownHome;
  const homeNorm = guestHome ? guestHome.replace(/\/+$/, "") : "";
  const sshDir = homeNorm ? `${homeNorm}/.ssh` : "";
  if (guestHome) occupied.add(guestHome);
  if ((home === "host" || home === "local") && !WIN && mach.info.hostDir) {
    occupied.add(mach.info.user === "root" ? mach.info.hostDir : mach.info.hostHome);
  }
  if (drive) occupied.add(mExtraTarget(drive));
  for (const m of mounts || []) {
    const src = String(m.source || "").trim();
    const srcTrim = src.replace(/\/+$/, "");
    const isBadHostRoot = !src
      || !srcTrim
      || srcTrim === "/."
      || /^(?:\\\\\?\\)?[A-Za-z]:(?:[\\/]*|[\\/]users[\\/]*)$/i.test(src)
      || ((WIN || mach.info.wsl) && /^\/mnt(?:\/[A-Za-z](?:\/users)?)?$/i.test(srcTrim));
    if (isBadHostRoot) return "Cannot mount host or drive root";
    const t = String(m.target || "").trim();
    if (!t.startsWith("/") || t.includes(":") || t.split("/").includes("..")) return "Mount path inside the machine must be absolute and cannot use '..' or ':'";
    const norm = "/" + t.split("/").filter((s) => s && s !== ".").join("/");
    if (
      reserved.has(norm)
      || norm.startsWith("/proc/")
      || norm.startsWith("/sys/")
      || norm.startsWith("/dev/")
      || norm.startsWith("/run/")
      || norm.startsWith("/var/run/")
    ) return `${norm} is reserved by the machine`;
    if (systemd && norm === "/tmp") return "/tmp conflicts with systemd tmpfs";
    if (sshKeys && sshDir && (norm === sshDir || norm.startsWith(`${sshDir}/`) || homeNorm.startsWith(`${norm}/`))) {
      return `Cannot mount onto ${norm} when ssh_authorized_keys is configured`;
    }
    if (occupied.has(norm)) return `${norm} collides with an existing machine folder`;
    if (seen.has(norm)) return `Duplicate mount target ${norm}`;
    seen.add(norm);
  }
  return "";
}

function mSettingsTab(m) {
  if (!m.id) return `<p class="muted">Settings are available once the machine is created.</p>`;
  if (m.busy || mach.restoring.has(m.name)) return `<p class="muted">Wait for the current operation to finish before changing settings.</p>`;
  if (!m.info) return `<p class="muted">Loading settings…</p>`;
  const row = (l, c, n = "") => `<div class="mset"><label>${l}</label><div>${c}${n ? `<small>${n}</small>` : ""}</div></div>`;
  const autoports = mach.ports.get(m.id)?.auto ?? m.autoports;
  const isAlpine = m.distro === "alpine";
  const storageRow = m.storagemb
    ? row("Storage", mLimBox("disk", m.storagemb, m.storagemb), "Can only be increased. Applies immediately, without restarting.")
    : row("Storage", "Shared disk", "Uses all available Kiri disk space. Set when the machine was made.");
  return `<form id="mset" class="msets">
    ${row("Name", `<input class="field" id="ms-name" aria-label="Name" value="${esc(m.name)}" autocomplete="off" spellcheck="false">`, `<span id="ms-err" class="mred"></span>`)}
    ${row("Processors", mLimBox("cpu", m.cpus))}
    ${row("Memory", mLimBox("mem", m.memmb), "The most it may use.")}
    ${storageRow}
    ${row("Start with Kiri", `<label class="toggle"><input type="checkbox" id="ms-auto"${m.auto === false ? "" : " checked"}> Start this machine when Kiri starts</label>`)}
    ${row("Ports", `<label class="toggle"><input type="checkbox" id="ms-ports"${autoports === false ? "" : " checked"}> Open its servers on localhost</label>`, "Loopback only. Never exposed on your network.")}
    ${row("SSH & VS Code", `<label class="toggle"><input type="checkbox" id="ms-ssh"${mach.ssh.enabled ? " checked" : ""}> Allow <span class="mono">ssh ${esc(m.name)}.kiri-machine</span> and Open in VS Code</label>`, "Uses Kiri's own key through a ProxyCommand, opening no SSH port.")}
    ${row("Home folder", `<span class="mono">${esc(mHomeOf(m))}</span>`, m.home === "host" && !WIN ? `<span class="mred">Shared with this ${mComputer()}. Deleting files here deletes them on your ${mComputer()}.</span> Set when the machine was made.` : "Set when the machine was made.")}
    ${row("Extra mounts", `<button type="button" class="btn" id="ms-addmount">Add folder…</button><div class="nm-mounts" id="ms-mounts" hidden></div>`, `<span id="ms-merr" class="mred"></span>`)}
    ${row("SSH agent", `<label class="toggle"><input type="checkbox" id="ms-sshagent"${m.sshAgent ? " checked" : ""}> Share host SSH keys with git and ssh inside the machine</label>`)}
    ${row("Host bridge", `<label class="toggle"><input type="checkbox" id="ms-bridge"${m.hostBridge ? " checked" : ""}> Open host browser (<span class="mono">kiri-open</span>) and share clipboard (<span class="mono">pbcopy</span>/<span class="mono">pbpaste</span>)</label>`, "Opt-in URL and clipboard bridge over a dedicated host socket.")}
    ${row("Docker access", `<label class="toggle"><input type="checkbox" id="ms-docker"${m.docker ? " checked" : ""}> Mount <span class="mono">/var/run/docker.sock</span> inside the machine</label>`, "Grants control of host containers.")}
    ${row("Background services", `<label class="toggle"><input type="checkbox" id="ms-sys"${m.systemd && !isAlpine ? " checked" : ""}${isAlpine ? " disabled" : ""}> Run systemd inside the machine</label>`, isAlpine ? "Alpine doesn't use systemd." : "Uses elevated privileges.")}
    <div class="mset"><span></span><div class="mset-save"><button class="btn primary" id="ms-save" disabled>Save</button><small id="ms-note">Applies immediately, without restarting the machine.</small></div></div>
  </form>`;
}

function mSettingsReady(m) {
  const f = $("mset");
  if (!f) return;
  const cloneMounts = (arr) => (Array.isArray(arr) ? arr : []).map((x) => ({
    source: String(x.source || ""),
    target: String(x.target || ""),
    ro: !!x.ro,
  }));
  const origMounts = cloneMounts(m.mounts);
  const mounts = cloneMounts(m.mounts);
  const orig = {
    name: m.name,
    cpus: m.cpus || "",
    memmb: m.memmb || "",
    storagemb: m.storagemb || "",
    auto: m.auto !== false,
    autoports: (mach.ports.get(m.id)?.auto ?? m.autoports) !== false,
    systemd: !!m.systemd,
    docker: !!m.docker,
    sshAgent: !!m.sshAgent,
    hostBridge: !!m.hostBridge,
    mountsJson: JSON.stringify(origMounts),
  };
  let lim;
  const drawMounts = () => {
    const box = $("ms-mounts");
    if (!box) return;
    box.hidden = !mounts.length;
    const keyStr = JSON.stringify(mounts.map((x) => x.source));
    if (box.dataset.mkey !== keyStr) {
      box.dataset.mkey = keyStr;
      box.innerHTML = mounts
        .map((x, idx) => `<div class="nm-mrow" data-msidx="${idx}"><span class="nm-path" title="${esc(x.source)}"><bdi>${esc(x.source)}</bdi></span><span class="muted">→</span><input class="field nm-mtgt" data-msmtgt="${idx}" aria-label="Mount path inside machine" value="${esc(x.target)}" autocomplete="off" spellcheck="false"><label class="nm-mro"><input type="checkbox" data-msmro="${idx}"${x.ro ? " checked" : ""}> RO</label><button type="button" class="btn" data-msmrm="${idx}" aria-label="Remove mount">×</button></div>`)
        .join("");
    }
  };
  const structuralDirty = () =>
    $("ms-sys").checked !== orig.systemd
    || $("ms-docker").checked !== orig.docker
    || $("ms-sshagent").checked !== orig.sshAgent
    || $("ms-bridge").checked !== orig.hostBridge
    || JSON.stringify(mounts) !== orig.mountsJson;
  const dirty = () => {
    if (!lim) return false;
    return $("ms-name").value.trim() !== orig.name
      || (lim.get("cpu") || "") !== orig.cpus
      || (lim.get("mem") || "") !== orig.memmb
      || (orig.storagemb ? (lim.get("disk") || "") !== orig.storagemb : false)
      || $("ms-auto").checked !== orig.auto
      || $("ms-ports").checked !== orig.autoports
      || structuralDirty();
  };
  const ok = () => {
    if (!lim) return;
    drawMounts();
    const n = $("ms-name").value.trim();
    const e = mBadName(n, m.name);
    $("ms-err").textContent = e;
    const mErr = mValidateMounts(mounts, {
      home: m.home === "host" || m.home === "local" ? m.home : "folder",
      drive: m.drive || "",
      systemd: $("ms-sys").checked,
    });
    $("ms-merr").textContent = mErr;
    const noteEl = $("ms-note");
    if (noteEl) {
      noteEl.textContent = structuralDirty()
        ? "Restarts this machine in place while keeping all installed packages and files."
        : "Applies immediately, without restarting the machine.";
    }
    $("ms-save").disabled = !!m.busy || mach.restoring.has(m.name) || !!e || !!mErr || lim.bad() || !dirty();
  };
  lim = mWireLimits(f, ok);
  drawMounts();
  f.addEventListener("click", (ev) => {
    if (ev.target.closest("#ms-addmount")) {
      mPick("dir", (d) => {
        if (!d) return;
        const base = mExtraTarget(d);
        const extraTgt = m.drive ? mExtraTarget(m.drive) : "";
        let target = base, n = 2;
        while (target === extraTgt || mounts.some((x) => x.target === target)) target = `${base}-${n++}`;
        mounts.push({ source: d, target, ro: false });
        ok();
      });
      return;
    }
    const rm = ev.target.closest("[data-msmrm]");
    if (rm) {
      const idx = Number(rm.dataset.msmrm);
      if (idx >= 0 && idx < mounts.length) {
        mounts.splice(idx, 1);
        ok();
      }
    }
  });
  f.addEventListener("input", (ev) => {
    const inp = ev.target.closest("[data-msmtgt]");
    if (inp) {
      const idx = Number(inp.dataset.msmtgt);
      if (mounts[idx]) mounts[idx].target = inp.value.trim();
    }
    ok();
  });
  f.addEventListener("change", (ev) => {
    if (ev.target?.id === "ms-ssh") {
      if (ev.target.checked) {
        ev.target.checked = false;
        mAskSshConsent(m.name, mGuestHome(m), false);
      } else {
        send("machinessh", { value: { action: "disable" } });
      }
      return;
    }
    const ro = ev.target.closest("[data-msmro]");
    if (ro) {
      const idx = Number(ro.dataset.msmro);
      if (mounts[idx]) mounts[idx].ro = ro.checked;
    }
    ok();
  });
  f.addEventListener("submit", (e) => {
    e.preventDefault();
    if (m.busy || mach.restoring.has(m.name)) return;
    const n = $("ms-name").value.trim();
    const mErr = mValidateMounts(mounts, {
      home: m.home === "host" || m.home === "local" ? m.home : "folder",
      drive: m.drive || "",
      systemd: $("ms-sys").checked,
    });
    if (mBadName(n, m.name) || mErr || lim.bad() || !dirty()) return;
    $("ms-save").disabled = true;
    const payload = { id: m.id, oldName: m.name, name: n };
    const nextCpu = lim.get("cpu") || "";
    const nextMem = lim.get("mem") || "";
    const nextDisk = orig.storagemb ? (lim.get("disk") || "") : "";
    const nextAuto = $("ms-auto").checked;
    const nextPorts = $("ms-ports").checked;
    const isStructural = structuralDirty();
    if (nextCpu !== orig.cpus) payload.cpus = nextCpu || null;
    if (nextMem !== orig.memmb) payload.memmb = nextMem || null;
    if (orig.storagemb && nextDisk !== orig.storagemb) payload.storagemb = nextDisk;
    if (nextAuto !== orig.auto) payload.auto = nextAuto;
    if (nextPorts !== orig.autoports) payload.autoports = nextPorts;
    if (isStructural) {
      payload.mounts = mounts.map((x) => ({ source: x.source, target: x.target, ro: !!x.ro }));
      payload.systemd = $("ms-sys").checked;
      payload.docker = $("ms-docker").checked;
      payload.sshAgent = $("ms-sshagent").checked;
      payload.hostBridge = $("ms-bridge").checked;
      mach.restoring.set(m.name, {
        oldId: m.id,
        snap: "",
        label: "Applying settings…",
        placeholder: { ...m, busy: "Applying settings…", fail: null },
      });
      render();
    }
    mach._lastAutoports = nextPorts !== orig.autoports ? nextPorts : undefined;
    send("machineupdate", { value: payload });
  });
}

function mWhy(m) {
  const f = m.fail;
  const acts = f.kind === "space"
    ? [["space", "Free up space"], ["retry", "Try again"]]
    : f.kind === "drive"
      ? [["retry", "Start again"], ...(m.id ? [["logs", "Show logs"]] : [["delete", "Delete"]])]
      : f.kind === "setup" && m.container?.State === "running"
        ? [["retry", "Try again"], ["logs", "Show logs"], ["dismissfail", "Dismiss"]]
        : [["retry", "Try again"], ["delete", "Delete"]];
  return `<div class="mfail" role="alert"><b>${esc(f.what)}</b><p>${esc(f.why)}</p><div>${acts.map(([k, l], i) => `<button class="btn${i ? "" : " primary"}" data-m="${k}" data-n="${esc(m.name)}">${l}</button>`).join("")}</div></div>`;
}

/* ---- Actions & Menu ---- */
function mMenu(btnEl, m) {
  mach.closeMenu?.(false);
  document.querySelector(".mmenu")?.remove();
  const busy = Boolean(m.busy || mach.restoring.has(m.name));
  const up = m.state === "running" && !busy;
  const web = mPortsList(m).find((p) => p.web && p.to);
  const it = (k, l, off, cls = "") => `<button role="menuitem" class="${cls}" data-m="${k}" data-n="${esc(m.name)}"${off ? " disabled" : ""}>${l}</button>`;
  const el = document.createElement("div");
  el.className = "menu mmenu";
  el.setAttribute("role", "menu");
  const extraEd = (mach.ssh.editors || [])
    .filter((ed) => ed !== "code")
    .map((ed) => {
      const lbl = { cursor: "Open in Cursor", windsurf: "Open in Windsurf", zed: "Open in Zed" }[ed];
      return lbl ? `<button role="menuitem" data-m="editor" data-ed="${esc(ed)}" data-n="${esc(m.name)}"${!up ? " disabled" : ""}>${lbl}</button>` : "";
    })
    .join("");
  el.innerHTML =
    it("shell", "Open a shell", !up) +
    it("extterm", "Open in Terminal", !up) +
    it("vscode", "Open in VS Code", !up) +
    extraEd +
    it("finder", !WIN && !LINUX ? "Show files in Finder" : "Browse files", !up) +
    it("web", web ? `Open localhost:${web.to} in the browser` : "Open in the browser", !up || !web) +
    `<hr>` +
    it("clone", "Clone…", busy || !m.id) +
    it("snapshots", "Snapshots", busy || !m.id) +
    it("export", mach.exporting.has(m.name) ? "Exporting…" : "Export…", busy || !m.id || mach.exporting.has(m.name)) +
    it("logs", "Boot logs", !m.id) +
    it("settings", "Settings", busy || !m.id) +
    `<hr>` +
    it("delete", "Delete", busy, "danger");
  document.body.append(el);
  const r = btnEl.getBoundingClientRect();
  el.style.top = `${Math.min(r.bottom + 4, innerHeight - el.offsetHeight - 8)}px`;
  el.style.left = `${Math.max(8, r.right - el.offsetWidth)}px`;
  const closeMenu = (restore) => {
    if (mach.closeMenu === closeMenu) mach.closeMenu = null;
    el.remove();
    document.removeEventListener("pointerup", onOutside);
    document.removeEventListener("keydown", onKey);
    if (restore) btnEl.focus?.();
  };
  mach.closeMenu = closeMenu;
  const onOutside = (e) => { if (!el.contains(e.target)) closeMenu(false); };
  const onKey = (e) => { if (e.key === "Escape") { e.preventDefault(); closeMenu(true); } };
  setTimeout(() => {
    document.addEventListener("pointerup", onOutside);
    document.addEventListener("keydown", onKey);
  }, 0);
  el.querySelector("button:not(:disabled)")?.focus();
}

function mAct(k, m) {
  if (!m) return;
  if (k === "start" && m.fail && !m.id) return mRetry(m);
  if (!m.id) return;
  delete ui.startErr[m.id];
  mach.pending.delete(m.name);
  if (k === "start" && typeof isSplitView === "function" && isSplitView("machines")) {
    openMachine(m.name, "overview", { drawer: true });
  }
  containerAction(k, m.id);
}

function mRemoveNow(m) {
  if (mach.restoring.has(m.name)) return;
  if (m.id && mach.deleting.has(m.id)) return;
  if (mach.open === m.name || (mach.openId && mach.openId === m.id)) machClose();
  mach.pending.delete(m.name);
  mach.snapshots.delete(m.name);
  mach.restoring.delete(m.name);
  if (m.id) {
    mach.deleting.set(m.id, m.name);
    ctrActing("remove", m.id);
    send("machinedelete", { value: { id: m.id, name: m.name } });
  } else {
    toast("ok", `${m.name} deleted`);
  }
  render();
}

function mDelete(m) {
  if (m.busy || mach.restoring.has(m.name)) return;
  const comp = mComputer();
  const stopping = m.state === "running" || m.container?.State === "paused" || m.container?.State === "restarting" ? "It will be stopped first. " : "";
  const body = m.home === "folder"
    ? `${stopping}Its packages, files, and snapshots go. The folder <span class="mono">${esc(m.folder)}</span> stays.`
    : m.home === "local"
      ? `${stopping}Everything in it goes, <b>its home folder and snapshots too</b>.${mach.info.hostDir ? ` Files under <span class="mono">${esc(mach.info.hostDir)}</span> stay.` : ""}`
      : `${stopping}Its packages, files, and snapshots go.${WIN ? "" : ` Your home folder on this ${comp} stays.`}`;
  confirmRemove(`Delete ${esc(m.name)}?`, body, "Delete", () => {
    mRemoveNow(m);
  });
}

function mRetry(m) {
  const req = m.createReq;
  if (m.fail?.kind === "setup" && m.id && req) {
    const p = mach.pending.get(m.name) || { ...m, createReq: req };
    p.fail = null;
    p.busy = "Setting up…";
    mach.pending.set(m.name, p);
    mRedraw();
    send("machinesetup", {
      value: {
        name: m.name,
        recipe: req.recipe || "",
        setupScript: req.setupScript || "",
        provision: req.provision || null,
      },
    });
  } else if (req && !m.id) {
    mach.pending.delete(m.name);
    mStartCreate(req);
  } else if (m.cloneReq && !m.id) {
    const p = mach.pending.get(m.name) || { ...m };
    p.fail = null;
    p.busy = `Cloning ${m.cloneReq.src}…`;
    mach.pending.set(m.name, p);
    mRedraw();
    send("machineclone", { value: m.cloneReq });
  } else if (m.id) {
    mach.pending.delete(m.name);
    mAct("start", m);
  }
}

function mStartCreate(req) {
  const cached = mHasCachedImage(req.image, req.intel ? "amd64" : "");
  mach.pending.set(req.name, {
    id: null,
    container: null,
    cname: `machine-${req.name}`,
    name: req.name,
    distro: req.distro,
    image: mDisplayImage(req.image),
    state: "stopped",
    status: "Creating",
    busy: cached ? "Setting up…" : "Downloading 0%",
    pull: cached ? null : 0,
    fail: null,
    home: req.home,
    folder: req.folder || "",
    drive: req.drive || "",
    systemd: !!req.systemd,
    docker: !!req.docker,
    sshAgent: !!req.sshAgent,
    hostBridge: !!req.hostBridge,
    mounts: Array.isArray(req.mounts) ? req.mounts : [],
    intel: !!req.intel,
    cpus: req.cpus || "",
    memmb: req.memmb || "",
    storagemb: req.storagemb || "",
    auto: true,
    ip: "",
    disk: 0,
    cpu: null,
    mem: null,
    createReq: req,
  });
  machClose();
  if (ui.view !== "machines") show("machines");
  if (typeof isSplitView === "function" && isSplitView("machines")) openMachine(req.name, "overview", { drawer: true });
  else render();
  send("machinecreate", { value: req });
}

/* ---- Native picker bridge ---- */
function mPick(kind, fn, defaultName = "") {
  mach.pickCb = { kind, fn };
  if (kind === "save") {
    send("machinepicksave", { value: { defaultName: defaultName || "machine.tar.gz" } });
    return;
  }
  if (kind === "config") {
    send("machinepickconfig");
    return;
  }
  send(kind === "dir" ? "machinepickfolder" : kind === "script" ? "machinepickscript" : "machinepickfile");
}

function mAskSshConsent(name, home, openAfter = true, editor = "code") {
  document.querySelector(".mssh-scrim")?.remove();
  const edLabel = { code: "VS Code", cursor: "Cursor", windsurf: "Windsurf", zed: "Zed" }[editor] || "VS Code";
  const scrim = document.createElement("div");
  scrim.className = "scrim mssh-scrim";
  scrim.innerHTML = `<div class="dialog" role="dialog" aria-modal="true" aria-labelledby="mssh-t">
    <h3 id="mssh-t">Connect ${esc(edLabel)} and SSH to Kiri machines?</h3>
    <p class="mlead">Kiri adds one <span class="mono">Include</span> line to your SSH config (<span class="mono">~/.ssh/config</span>) for <span class="mono">*.kiri-machine</span>.</p>
    <p class="mlead">Kiri makes its own key and never copies yours. Connections pass through <span class="mono">kiri machine ssh-proxy</span> with no SSH port opened. You can turn this off anytime in machine Settings.</p>
    <div class="row-end"><span></span><span><button type="button" class="btn" data-x>Cancel</button> <button type="button" class="btn primary" id="mssh-ok">${openAfter ? `Enable and open in ${esc(edLabel)}` : "Enable SSH"}</button></span></div>
  </div>`;
  document.body.append(scrim);
  const close = () => { scrim.remove(); document.removeEventListener("keydown", key, true); };
  const key = (e) => { if (e.key === "Escape") { e.stopPropagation(); close(); } };
  document.addEventListener("keydown", key, true);
  scrim.addEventListener("click", (e) => {
    if (e.target === scrim || e.target.closest("[data-x]")) return close();
    if (e.target.closest("#mssh-ok")) {
      close();
      send("machinessh", { value: openAfter ? { action: "enable", openAfter: name, home, editor } : { action: "enable" } });
    }
  });
  scrim.querySelector("#mssh-ok")?.focus();
}

/* ---- New machine dialog ---- */
function newMachine(first) {
  const have = mHave(), own = WIN ? "local" : "host", comp = mComputer();
  const f = {
    distro: M_KINDS.includes(first) ? first : "ubuntu",
    name: "",
    touched: false,
    home: own,
    folder: "",
    fat: false,
    drive: "",
    mounts: [],
    systemd: false,
    docker: false,
    sshAgent: false,
    hostBridge: false,
    image: "",
    ver: "",
    intel: false,
    recipe: "",
    setupScript: "",
    configPath: "",
    configFile: "",
    configMounts: [],
    configOrig: null,
    configImportSeq: 0,
    storagePinned: false,
    provision: null,
    autoStart: true,
    autoports: true,
    cpu: have.cpu,
    mem: have.mem,
    mu: have.mem < 1024 ? "MB" : "GB",
    disk: have.disk,
    du: have.disk < 1024 ? "MB" : "GB",
    picked: "",
  };
  const free = () => mFreeName(f.distro === "custom" ? "machine" : f.distro);
  f.name = free();
  const H = [
    ...(WIN ? [] : [["host", LINUX ? "Host home" : "Mac home"]]),
    ["local", "Isolated"],
    ["folder", "Folder"],
  ];
  const row = (id, t, c, hid, role) => `<div class="nm-r" id="r-${id}"${hid ? " hidden" : ""}><div class="t">${t}<small id="s-${id}"${role ? ` role="${role}"` : ""}></small></div><div class="nm-c">${c}</div></div>`;
  const step = (k, l) => `<div class="nm-st" data-k="${k}"><button type="button" data-by="-1" aria-label="Less: ${l}">−</button><label class="nm-v"><input aria-label="${l}" aria-describedby="s-${k}" inputmode="decimal" autocomplete="off" spellcheck="false"></label>${k === "mem" || k === "disk" ? `<span class="nm-u"><select id="${k === "mem" ? "n-mu" : "n-du"}" aria-label="${l} unit"><option>MB</option><option>GB</option></select></span>` : ""}<button type="button" data-by="1" aria-label="More: ${l}">+</button></div>`;
  const sw = (id, l) => `<input type="checkbox" role="switch" class="nm-sw" id="${id}" aria-label="${l}">`;
  const os = `<div class="nm-os" role="radiogroup" aria-label="Linux">${M_KINDS.map((k) => `<button type="button" role="radio" data-os="${k}" style="${mDistroVars(k)}"><span class="nm-os-ico">${mLogoSvg(k)}</span><span class="nm-os-t"><span class="nm-os-n">${mNameOf(k)}</span><small data-sz="${k}"></small></span></button>`).join("")}</div>`;
  const homeSeg = `<div class="nm-seg" role="radiogroup" aria-label="Home folder">${H.map(([v, l]) => `<button type="button" role="radio" data-home="${v}" aria-checked="false">${l}</button>`).join("")}</div><select id="n-home" aria-label="Home folder" hidden>${H.map(([v, l]) => `<option value="${v}">${l}</option>`).join("")}</select>`;
  const advRows = row("sshagent", "SSH agent", sw("n-sshagent", "SSH agent forwarding"))
    + row("bridge", "Host bridge", sw("n-bridge", "Host browser and clipboard bridge"))
    + row("docker", "Docker access", sw("n-docker", "Docker access"))
    + row("sys", "Background services", sw("n-sys", "Background services"))
    + (mIsIntelHost() ? "" : row("intel", "Intel machine", sw("n-intel", "Intel machine")));
  const rows = row("name", "Name", `<input class="field" id="n-name" aria-label="Name" aria-describedby="s-name" autocomplete="off" spellcheck="false">`, false, "alert")
    + row("img", "Image", `<input class="field" id="n-img" aria-label="Image" placeholder="Such as node:22" autocomplete="off" spellcheck="false"><button type="button" class="btn" id="n-file">Open file…</button>`, true)
    + row("ver", "Version", `<select id="n-ver" aria-label="Version"></select><span class="nm-one" id="n-one" hidden></span>`)
    + `<div class="nm-r" id="r-home"><div class="t">Home folder</div><div class="nm-c">${homeSeg}</div></div>`
    + `<small class="nm-hsub" id="s-home"></small>`
    + `<div class="nm-hmap" id="n-hmap"><div class="nm-hmap-row"><span class="nm-hmap-tag" id="n-htag"></span><span class="nm-hmap-p" id="p-dir"><bdi></bdi></span><span class="nm-hmap-arr" id="n-harr" aria-hidden="true"></span><span class="nm-hmap-g" id="n-hg"></span><button type="button" class="btn" id="n-ch" hidden>Change</button></div><div class="nm-hmap-note" id="n-hnote"></div></div>`
    + row("extra", "Extra folder", `<span class="nm-path" id="p-extra"><bdi></bdi></span><button type="button" class="btn" id="n-noextra">Remove</button>`, true)
    + row("mounts", "Extra mounts", `<button type="button" class="btn" id="n-addmount">Add folder…</button>`)
    + `<div class="nm-mounts" id="n-mounts" hidden></div>`
    + row("cpu", "Processors", step("cpu", "Processors"), false, "status")
    + row("mem", "Memory", step("mem", "Memory"), false, "status")
    + row("disk", "Storage", step("disk", "Storage"), false, "status")
    + row("rec", "Start with", `<span class="nm-ri" id="n-ri"></span><select id="n-rec" aria-label="Start with">${M_RECIPES.map(([v, l]) => `<option value="${esc(v)}">${esc(l)}</option>`).join("")}</select>`)
    + row("script", "Script", `<span class="nm-path" id="p-script"><bdi></bdi></span><button type="button" class="btn" id="n-chrec">Change</button>`, true)
    + row("cfg", "Config file", `<span class="nm-path" id="p-cfg"><bdi></bdi></span><button type="button" class="btn" id="n-clrcfg">Clear</button>`, true)
    + `<details class="nm-adv" id="n-adv"><summary class="nm-adv-h"><span class="nm-adv-t"><svg class="nm-adv-chev" viewBox="0 0 16 16" aria-hidden="true"><path d="M6 3.5L10.5 8 6 12.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>Advanced options</span><span class="nm-adv-meta" id="n-adv-meta"></span></summary><div class="nm-adv-body">${advRows}</div></details>`;
  const stage = `<div class="nm-stage">
    <div class="nm-stage-h"><h3>New machine</h3><button type="button" class="btn" id="n-importcfg">Import config…</button></div>
    <div class="nm-showcase">
      <div class="nm-emblem" id="nm-h-logo"></div>
      <div class="nm-hero-id">
        <div class="nm-hname" id="nm-h-name"></div>
        <div class="nm-hver" id="nm-h-ver"></div>
        <p class="nm-habout" id="nm-h-about"></p>
      </div>
      <div class="nm-sbar"><span class="nm-badges" id="nm-h-badges"></span></div>
    </div>
    <div class="nm-specs">
      <div class="nm-spec"><span class="nm-iso" id="nm-h-cpubar"></span><span class="nm-spec-k"><b id="nm-h-cpu"></b> <span id="nm-h-cpuk"></span></span></div>
      <div class="nm-spec"><span class="nm-iso" id="nm-h-membar"></span><span class="nm-spec-k"><b id="nm-h-mem"></b> memory</span></div>
      <div class="nm-spec nm-spec-wide"><span class="nm-iso" id="nm-h-diskbar"></span><span class="nm-spec-k"><b id="nm-h-disk"></b> storage</span></div>
    </div>
  </div>`;
  const cmd = `<div class="mcmd nm-cmd" id="n-cmd" hidden><code></code><span></span></div>`;
  const foot = `<div class="nm-foot-wrap">${cmd}<div class="nm-f"><span class="nm-f-l"><span id="n-size"></span><button type="button" class="nm-cmdb" id="n-cmdb" title="Show the command" aria-label="Show the command" aria-expanded="false"><svg viewBox="0 0 256 256" aria-hidden="true"><path d="${PH.shell}"/></svg>Command</button></span><span class="nm-f-r"><button type="button" class="btn" data-x>Cancel</button><button type="submit" class="btn primary" id="n-go">Create</button></span></div></div>`;
  const scrim = document.createElement("div");
  scrim.className = "scrim";
  scrim.innerHTML = `<form class="dialog nm" role="dialog" aria-modal="true" aria-label="New machine"><div class="nm-body">${stage}<div class="nm-pane">${os}<div class="nm-os-div" aria-hidden="true"></div><div class="nm-form">${rows}</div></div></div>${foot}</form>`;
  document.body.append(scrim);

  const dlg = scrim.querySelector(".dialog.nm");
  const q = (s) => scrim.querySelector(s), note = (id, t, c = "") => { const e = q("#s-" + id); if (e && (e.innerHTML !== t || e.className !== c)) { e.innerHTML = t; e.className = c; } };
  const close = () => { clearTimeout(wait.cpu); clearTimeout(wait.mem); clearTimeout(wait.disk); mach.pickCb = null; scrim.remove(); document.removeEventListener("keydown", key, true); };
  const key = (e) => { if (e.key === "Escape") { e.stopPropagation(); close(); } };
  document.addEventListener("keydown", key, true);
  const unitKey = (k) => (k === "disk" ? "du" : "mu");
  const show1 = (k) => {
    if (k === "cpu") return String(+f.cpu.toFixed(2));
    const u = f[unitKey(k)];
    return String(u === "GB" ? +(f[k] / 1024).toFixed(2) : Math.round(f[k]));
  };
  const fit = (i) => {
    const k = i.closest("[data-k]").dataset.k;
    i.style.width = `${Math.max(1, i.value.length) + 0.3}ch`;
    if (k === "mem" && q("#n-mu").value !== f.mu) q("#n-mu").value = f.mu;
    if (k === "disk" && q("#n-du").value !== f.du) q("#n-du").value = f.du;
  };
  const wait = {};
  const badLim = {};
  const editing = {};
  let wasOnlyIntel = false;

  const setOs = (k) => {
    f.distro = k;
    f.ver = k === "custom" ? "" : M_VERS[k][0][0];
    if (!f.touched) f.name = free();
    if (k !== "custom") {
      q("#n-ver").innerHTML = M_VERS[k].map((x) => `<option value="${x[0]}">${x[1]}${x[5] ? ` (${x[5].replace(/^(?!Kiri)[A-Z](?=[a-z])/, (c) => c.toLowerCase())})` : ""}</option>`).join("");
    }
  };

  const img = () => (f.distro === "custom" ? f.image : `${M_DIST[f.distro][2].split(":")[0]}:${f.ver}`);

  const drawHero = (cu, v, only) => {
    dlg.setAttribute("style", mDistroVars(f.distro));
    q("#nm-h-logo").innerHTML = mLogoSvg(f.distro);
    const hn = q("#nm-h-name");
    hn.textContent = f.name || "unnamed";
    hn.classList.toggle("dim", !f.name);
    const imgLabel = f.image ? (f.image.split(/[\\/]/).pop() || f.image) : "Custom image";
    q("#nm-h-ver").textContent = `${cu ? imgLabel : `${mNameOf(f.distro)} ${v.label}`}, ${(mIsIntelHost() || only || f.intel) ? "Intel" : "Arm"}`;

    const badges = [];
    if (f.recipe) {
      const rName = f.recipe === "file" ? "Script" : M_RECIPES.find((r) => r[0] === f.recipe)?.[1] || "";
      badges.push(`<span class="nm-badge">${mRecIcon(f.recipe)}<span>${esc(rName)}</span></span>`);
    }
    if (f.systemd) badges.push(`<span class="nm-badge">systemd</span>`);
    if (f.docker) badges.push(`<span class="nm-badge">docker</span>`);
    if (f.sshAgent) badges.push(`<span class="nm-badge">ssh-agent</span>`);
    if (f.hostBridge) badges.push(`<span class="nm-badge">host-bridge</span>`);
    q("#nm-h-badges").innerHTML = badges.join("");

    const cpuVal = +f.cpu.toFixed(2);
    q("#nm-h-cpu").textContent = String(cpuVal);
    q("#nm-h-cpubar").innerHTML = mCpuChipSvg(f.cpu, Math.max(1, Math.min(64, Math.round(have.cpu))));
    q("#nm-h-cpuk").textContent = f.cpu === 1 ? "processor" : "processors";

    const memText = f.mu === "GB" ? `${+(f.mem / 1024).toFixed(2)} GB` : `${Math.round(f.mem)} MB`;
    q("#nm-h-mem").textContent = memText;
    q("#nm-h-membar").innerHTML = mMemStickSvg(f.mem / have.mem);

    const diskText = f.du === "GB" ? `${+(f.disk / 1024).toFixed(2)} GB` : `${Math.round(f.disk)} MB`;
    q("#nm-h-disk").textContent = diskText;
    q("#nm-h-diskbar").innerHTML = mDiskSvg(f.disk / have.disk);

    q("#nm-h-about").textContent = M_ABOUT_SHORT[f.distro];
  };

  const draw = () => {
    const cu = f.distro === "custom", v = cu ? null : mVerOf(f.distro, f.ver), al = f.distro === "alpine", only = !!v?.intel, bad = mBadName(f.name);
    scrim.querySelectorAll("[data-os]").forEach((b) => {
      const k = b.dataset.os, on = k === f.distro;
      b.setAttribute("aria-checked", on);
      b.tabIndex = on ? 0 : -1;
      b.querySelector("[data-sz]").textContent = k === "custom" ? "" : mMbSay(mVerOf(k, on ? f.ver : undefined).mb);
    });
    if (q("#n-name").value !== f.name) q("#n-name").value = f.name;
    q("#n-name").setAttribute("aria-invalid", String(!!bad));
    note("name", esc(bad), "bad");
    q("#r-img").hidden = !cu; q("#r-ver").hidden = cu;
    if (v) {
      const one = M_VERS[f.distro].length === 1;
      q("#n-ver").hidden = one; q("#n-one").hidden = !one; q("#n-one").textContent = v.label; q("#n-ver").value = f.ver;
      note("ver", v.until === "Rolling" ? "Always updating" : `Updates until ${v.until}`);
    }
    q("#n-home").value = f.home;
    scrim.querySelectorAll("[data-home]").forEach((b) => b.setAttribute("aria-checked", String(b.dataset.home === f.home)));
    const link = (id, t) => ` <button type="button" class="linkish" id="${id}">${t}</button>`;
    const path = (id, p) => { q("#r-" + id).hidden = !p; q(`#p-${id} bdi`).textContent = p; q("#p-" + id).title = p; };
    const hmap = q("#n-hmap"), htag = q("#n-htag"), hdir = q("#p-dir"), harr = q("#n-harr"), hg = q("#n-hg"), hch = q("#n-ch"), hnote = q("#n-hnote");
    const hostPath = mach.info.hostHome || (LINUX ? "/home/user" : "/Users/user");
    const ownPath = mach.info.ownHome || (WIN ? "/root" : LINUX ? "/var/home/user" : "/home/user");
    if (f.home === "host") {
      note("home", `Shared live with this ${comp}. Deleting files here deletes them on your ${comp}.`, "nm-hsub live");
      if (hmap) hmap.className = "nm-hmap live";
      if (htag) htag.textContent = LINUX ? "Host" : "Mac";
      if (hdir) { hdir.querySelector("bdi").textContent = hostPath; hdir.title = hostPath; }
      if (harr) harr.textContent = "↔";
      if (hg) { hg.textContent = `~ (${hostPath})`; hg.title = hostPath; }
      if (hch) hch.hidden = true;
      if (hnote) { hnote.className = "nm-hmap-note"; hnote.textContent = ""; }
    } else if (f.home === "local") {
      note("home", `Stored on Linux ext4 inside Kiri's disk, separate from your ${comp}'s home folder. Fast and included in snapshots.`, "nm-hsub");
      if (hmap) hmap.className = "nm-hmap";
      if (htag) htag.textContent = "Linux";
      if (hdir) { hdir.querySelector("bdi").textContent = ownPath; hdir.title = ownPath; }
      if (harr) harr.textContent = "";
      if (hg) { hg.textContent = `~ (${ownPath})`; hg.title = ownPath; }
      if (hch) hch.hidden = true;
      if (hnote) {
        hnote.className = "nm-hmap-note";
        const dp = mach.info.diskPath;
        hnote.innerHTML = dp ? `Disk: <span class="mono" title="${esc(dp)}">${esc(dp)}</span>` : "Stored inside Kiri's virtual disk.";
      }
    } else {
      note("home", f.folder ? `Mounted live as ${esc(ownPath)} (~) inside the machine.` : `Choose a folder on this ${comp} to mount as ${esc(ownPath)} (~).`, "nm-hsub");
      if (hmap) hmap.className = `nm-hmap${f.fat ? " warn" : ""}`;
      if (htag) htag.textContent = "Folder";
      if (hdir) { hdir.querySelector("bdi").textContent = f.folder || "No folder chosen"; hdir.title = f.folder || ""; }
      if (harr) harr.textContent = f.folder ? "↔" : "";
      if (hg) { hg.textContent = f.folder ? ownPath : ""; hg.title = ownPath; }
      if (hch) { hch.hidden = false; hch.textContent = f.folder ? "Change" : "Choose…"; }
      if (hnote) {
        hnote.className = `nm-hmap-note${f.fat ? " warn" : ""}`;
        hnote.innerHTML = f.fat ? `Can't keep Linux permissions on this drive.${link("n-extra", "Use as an extra folder")}` : "";
      }
    }
    path("extra", f.drive);
    const badMounts = mValidateMounts(f.mounts, {
      home: f.home,
      drive: f.drive,
      systemd: f.systemd,
      sshKeys: Boolean(f.provision?.ssh_authorized_keys?.length),
    });
    note("mounts", badMounts ? esc(badMounts) : f.mounts.length ? `${f.mounts.length} ${f.mounts.length === 1 ? "folder" : "folders"} mounted into the machine` : "Mount extra host folders at custom paths", badMounts ? "bad" : "");
    const mBox = q("#n-mounts");
    if (mBox) {
      mBox.hidden = !f.mounts.length;
      const keyStr = `${f.configImportSeq}:${JSON.stringify(f.mounts.map((m) => m.source))}`;
      if (mBox.dataset.mkey !== keyStr) {
        mBox.dataset.mkey = keyStr;
        mBox.innerHTML = f.mounts
          .map((m, idx) => `<div class="nm-mrow" data-midx="${idx}"><span class="nm-path" title="${esc(m.source)}"><bdi>${esc(m.source)}</bdi></span><span class="muted">→</span><input class="field nm-mtgt" data-mtgt="${idx}" aria-label="Mount path inside machine" value="${esc(m.target)}" autocomplete="off" spellcheck="false"><label class="nm-mro"><input type="checkbox" data-mro="${idx}"${m.ro ? " checked" : ""}> RO</label><button type="button" class="btn" data-mrm="${idx}" aria-label="Remove mount">×</button></div>`)
          .join("");
      }
    }
    for (const k of ["cpu", "mem", "disk"]) {
      const b = q(`[data-k=${k}]`), i = b.querySelector("input");
      if (document.activeElement !== i && !editing[k]) i.value = show1(k);
      fit(i);
      i.setAttribute("aria-invalid", String(!!badLim[k]));
      b.querySelector('[data-by="-1"]').disabled = f[k] <= M_LOW[k];
      b.querySelector('[data-by="1"]').disabled = f[k] >= have[k];
      const all = k === "cpu" ? have.cpu : mMemSay(have[k]);
      const okNote = k === "disk"
        ? (f[k] >= have[k] && !f.storagePinned ? `Shared, up to ${all}` : `Of ${all} (grows as used)`)
        : (f[k] >= have[k] ? `All ${all}` : `Of ${all}`);
      note(k, badLim[k] || okNote, badLim[k] ? "bad" : "");
    }
    q("#n-rec").value = f.recipe; q("#n-ri").innerHTML = mRecIcon(f.recipe);
    path("script", f.recipe === "file" ? f.setupScript : "");
    path("cfg", f.configFile || "");
    const badSshKeys = Boolean(f.provision?.ssh_authorized_keys?.length && f.home !== "local");
    if (f.configFile) {
      if (badSshKeys) {
        note("cfg", "SSH authorized keys require its own home folder (home: local)", "bad");
      } else {
        const p = f.provision || {};
        const parts = [];
        if (p.packages?.length) parts.push(`${p.packages.length} pkg`);
        if (p.write_files?.length) parts.push(`${p.write_files.length} file`);
        if (p.ssh_authorized_keys?.length) parts.push(`${p.ssh_authorized_keys.length} key`);
        if (p.runcmd?.length) parts.push(`${p.runcmd.length} cmd`);
        if (!f.autoStart) parts.push("auto-start off");
        if (!f.autoports) parts.push("auto-ports off");
        note("cfg", parts.length ? `Config: ${parts.join(", ")}` : "Loaded machine settings from YAML");
      }
    } else {
      note("cfg", "");
    }
    q("#n-sshagent").checked = f.sshAgent;
    note("sshagent", "Share your host SSH keys with git and ssh inside the machine");
    q("#n-bridge").checked = f.hostBridge;
    note("bridge", "Enable kiri-open, pbcopy, and pbpaste for host browser and clipboard");
    q("#n-docker").checked = f.docker;
    note("docker", "Mounts /var/run/docker.sock (grants control of host containers)");
    if (al) f.systemd = false;
    q("#n-sys").disabled = al; q("#n-sys").checked = f.systemd;
    note("sys", al ? "Alpine doesn't use systemd" : "Runs systemd (elevated privileges)");
    const it = q("#n-intel");
    if (it) {
      it.disabled = only; it.checked = only || f.intel;
      note("intel", only ? `${mNameOf(f.distro)} is Intel only. Slower on this ${comp}` : `Slower on this ${comp}`);
      if (only && !wasOnlyIntel) {
        const adv = q("#n-adv");
        if (adv) adv.open = true;
      }
    }
    wasOnlyIntel = only;
    const advCount = (f.sshAgent ? 1 : 0) + (f.hostBridge ? 1 : 0) + (f.docker ? 1 : 0) + (f.systemd ? 1 : 0) + (it && (only || f.intel) ? 1 : 0);
    const advMeta = q("#n-adv-meta");
    if (advMeta) advMeta.textContent = advCount ? `${advCount} enabled` : "";
    const setupFlag = f.recipe === "file"
      ? (f.setupScript ? ` --setup ${mShQuote(f.setupScript)}` : " --setup setup.sh")
      : f.recipe ? ` --setup ${f.recipe}` : "";
    const sameMount = (a, b) => a.source === b.source && a.target === b.target && !!a.ro === !!b.ro;
    const orig = f.configOrig;
    const cfgStillValid = Boolean(
      f.configPath
      && orig
      && !(orig.docker && !f.docker)
      && !(orig.sshAgent && !f.sshAgent)
      && !(orig.hostBridge && !f.hostBridge)
      && !(orig.systemd && !f.systemd)
      && !(orig.intel && !(only || f.intel))
      && !(orig.drive && f.drive !== orig.drive)
      && !(orig.cpus != null && orig.cpus < have.cpu && f.cpu >= have.cpu)
      && !(orig.mem != null && orig.mem < have.mem && f.mem >= have.mem)
      && !(orig.disk != null && f.disk >= have.disk && !f.storagePinned)
      && f.configMounts.every((cm) => f.mounts.some((m) => m.target === cm.target))
    );
    const homeNeedsFlag = f.home !== own || (cfgStillValid && Boolean(orig.home) && orig.home !== own);
    const h = homeNeedsFlag ? ` --home ${f.home === "folder" ? mShQuote(f.folder) : f.home}` : "";
    const cliMounts = cfgStillValid
      ? f.mounts.filter((m) => !f.configMounts.some((cm) => sameMount(m, cm)))
      : f.mounts;
    const mountFlags = cliMounts.map((m) => ` --mount ${mShQuote(`${m.source}:${m.target}${m.ro ? ":ro" : ""}`)}`).join("");
    const cfgFlag = cfgStillValid ? ` --config ${mShQuote(f.configPath)}` : "";
    const wantStorage = f.disk < have.disk || f.storagePinned;
    const c = `kiri machine create ${f.name || "NAME"} ${cu ? `--image ${mShQuote(f.image || "IMAGE")}` : `--distro ${f.distro}${f.ver === M_DEFAULT_TAG[f.distro] ? "" : ":" + f.ver}`}${cfgFlag}${h}${f.drive ? ` --folder ${mShQuote(f.drive)}` : ""}${mountFlags}${f.docker ? " --docker" : ""}${f.sshAgent ? " --ssh-agent" : ""}${f.hostBridge ? " --host-bridge" : ""}${f.systemd ? " --systemd" : ""}${only || f.intel ? " --arch amd64" : ""}${f.cpu < have.cpu ? ` --cpus ${+f.cpu.toFixed(2)}` : ""}${f.mem < have.mem ? ` --memory ${mMemFlag(f.mem)}` : ""}${wantStorage ? ` --storage ${mMemFlag(f.disk)}` : ""}${setupFlag}`;
    q("#n-cmd code").textContent = c; q("#n-cmd span").innerHTML = copyBtn(c, "command");
    q("#n-size").textContent = cu ? "" : mHasCachedImage(img(), (only || f.intel) ? "amd64" : "") ? "Already downloaded" : `${mMbSay(v.mb)} to download`;
    const hasErr = !!bad || !!badLim.cpu || !!badLim.mem || !!badLim.disk || !!badMounts || badSshKeys;
    const hasWarn = f.home === "folder" && (!f.folder || f.fat);
    const blocked = hasErr || (cu && !f.image) || hasWarn || (f.recipe === "file" && !f.setupScript);
    q("#n-go").disabled = blocked;
    drawHero(cu, v, only);
  };

  const lim = (k, d) => {
    clearTimeout(wait[k]); delete badLim[k]; delete editing[k];
    if (k === "disk") {
      f.disk = mDiskStep(f.disk, d, M_LOW.disk, have.disk);
      f.du = f.disk < 1024 ? "MB" : "GB";
      if (f.disk >= have.disk) f.storagePinned = false;
    } else {
      const st = k === "cpu" ? 0.5 : (f.mem + d < 1024 ? 128 : 512), n = f[k] / st;
      f[k] = Math.min(have[k], Math.max(M_LOW[k], (d > 0 ? Math.floor(n + 1e-6) + 1 : Math.ceil(n - 1e-6) - 1) * st));
      if (k === "mem") f.mu = f.mem < 1024 ? "MB" : "GB";
    }
    q(`[data-k=${k}] input`).value = show1(k);
    draw();
  };
  const pickDir = () => {
    const was = f.home;
    mPick("dir", (d, fat) => {
      if (d) Object.assign(f, { home: "folder", folder: d, fat: !!fat });
      else if (!f.folder) f.home = was;
      draw();
    });
  };
  const pickRec = () => {
    const was = f.recipe === "file" && f.setupScript ? "file" : "";
    mPick("script", (p) => {
      if (p) { f.recipe = "file"; f.setupScript = p; }
      else if (!f.setupScript) f.recipe = was;
      draw();
    });
  };

  scrim.addEventListener("click", (e) => {
    const at = (s) => e.target.closest(s);
    if (e.target === scrim || at("[data-x]")) return close();
    const o = at("[data-os]"), s = at("[data-by]"), hm = at("[data-home]");
    if (o) { setOs(o.dataset.os); draw(); if (f.distro === "custom") q("#n-img").focus(); return; }
    if (hm) {
      const next = hm.dataset.home;
      if (next === "folder") return f.folder ? (f.home = "folder", draw()) : pickDir();
      f.home = next;
      return draw();
    }
    if (s) return lim(s.parentNode.dataset.k, +s.dataset.by);
    if (at("#n-cmdb")) { const x = q("#n-cmd"); x.hidden = !x.hidden; q("#n-cmdb").setAttribute("aria-expanded", !x.hidden); return; }
    if (at("#n-ch")) return pickDir();
    if (at("#n-chrec")) return pickRec();
    if (at("#n-clrcfg")) { f.configPath = ""; f.configFile = ""; f.configMounts = []; f.configOrig = null; f.storagePinned = false; f.provision = null; f.autoStart = true; f.autoports = true; return draw(); }
    if (at("#n-importcfg")) {
      return mPick("config", (ev) => {
        if (!ev || ev.cancelled) return;
        if (ev.error) { toast("error", ev.error); return; }
        const cfg = ev.config || {};
        // Reset all config-populated fields before applying the new YAML so
        // values from a previous import never leak into the new one.
        setOs("ubuntu");
        f.image = q("#n-img").value = "";
        f.home = own;
        f.folder = "";
        f.fat = false;
        f.drive = "";
        f.mounts = [];
        f.configMounts = [];
        f.cpu = have.cpu;
        f.mem = have.mem;
        f.mu = have.mem < 1024 ? "MB" : "GB";
        f.disk = have.disk;
        f.du = have.disk < 1024 ? "MB" : "GB";
        f.storagePinned = false;
        f.systemd = false;
        f.docker = false;
        f.sshAgent = false;
        f.hostBridge = false;
        f.intel = false;
        f.autoStart = true;
        f.autoports = true;
        f.provision = null;

        f.configPath = ev.path || "";
        f.configFile = ev.fileName || "machine.yaml";
        f.autoStart = cfg.auto_start != null ? !!cfg.auto_start : true;
        f.autoports = cfg.autoports != null ? !!cfg.autoports : true;
        if (cfg.distro) {
          const rawDistro = String(cfg.distro);
          const colon = rawDistro.indexOf(":");
          const base = colon >= 0 ? rawDistro.slice(0, colon) : rawDistro;
          const tag = colon >= 0 ? rawDistro.slice(colon + 1) : "";
          if (M_KINDS.includes(base) && base !== "custom") {
            if (!tag) {
              setOs(base);
            } else {
              const matched = M_VERS[base]?.find((x) => x[0] === tag || x[1] === tag || x[1].split(" ")[0] === tag);
              if (matched) {
                setOs(base);
                f.ver = matched[0];
              } else {
                setOs("custom");
                f.image = q("#n-img").value = rawDistro;
              }
            }
          } else {
            setOs("custom");
            f.image = q("#n-img").value = rawDistro;
          }
        } else if (cfg.image) {
          setOs("custom");
          f.image = q("#n-img").value = String(cfg.image);
        }
        if (cfg.home === "host" && !WIN) { f.home = "host"; f.folder = ""; f.fat = false; }
        else if (cfg.home === "local") { f.home = "local"; f.folder = ""; f.fat = false; }
        else if (cfg.home && cfg.home !== "host") { f.home = "folder"; f.folder = String(cfg.home); f.fat = false; }
        if (cfg.folder) f.drive = String(cfg.folder);
        if (Array.isArray(cfg.mounts)) {
          f.mounts = cfg.mounts.map((m) => ({ source: String(m.source || ""), target: String(m.target || ""), ro: !!m.ro }));
          f.configMounts = f.mounts.map((m) => ({ ...m }));
        }
        if (cfg.cpus != null) f.cpu = Math.min(have.cpu, Math.max(M_LOW.cpu, Number(cfg.cpus)));
        if (cfg.memory_mb != null) { f.mem = Math.min(have.mem, Math.max(M_LOW.mem, Number(cfg.memory_mb))); f.mu = f.mem < 1024 ? "MB" : "GB"; }
        if (cfg.storage_mb != null) {
          f.disk = Math.min(have.disk, Math.max(M_LOW.disk, Number(cfg.storage_mb)));
          f.du = f.disk < 1024 ? "MB" : "GB";
          f.storagePinned = true;
        }
        if (cfg.systemd != null) f.systemd = !!cfg.systemd;
        if (cfg.docker != null) f.docker = !!cfg.docker;
        if (cfg.ssh_agent != null) f.sshAgent = !!cfg.ssh_agent;
        if (cfg.host_bridge != null) f.hostBridge = !!cfg.host_bridge;
        if (cfg.arch) {
          const normArch = String(cfg.arch).trim().replace(/^linux\//, "");
          if (normArch === "amd64" || normArch === "x86_64") f.intel = true;
        }
        f.provision = cfg.provision || null;
        f.configOrig = {
          home: cfg.home ? (cfg.home === "host" ? "host" : cfg.home === "local" ? "local" : "folder") : "",
          drive: f.drive,
          docker: f.docker,
          sshAgent: f.sshAgent,
          hostBridge: f.hostBridge,
          systemd: f.systemd,
          intel: f.intel,
          cpus: cfg.cpus != null ? f.cpu : null,
          mem: cfg.memory_mb != null ? f.mem : null,
          disk: cfg.storage_mb != null ? f.disk : null,
        };
        f.configImportSeq += 1;
        wasOnlyIntel = false;
        const adv = q("#n-adv");
        if (adv) adv.open = Boolean(f.sshAgent || f.hostBridge || f.docker || f.systemd || (!mIsIntelHost() && f.intel));
        draw();
      });
    }
    if (at("#n-extra")) { Object.assign(f, { home: "local", drive: f.folder, folder: "", fat: false }); return draw(); }
    if (at("#n-noextra")) { f.drive = ""; return draw(); }
    if (at("#n-addmount")) {
      return mPick("dir", (d) => {
        if (d) {
          const base = mExtraTarget(d);
          const extraTgt = f.drive ? mExtraTarget(f.drive) : "";
          let target = base, n = 2;
          while (target === extraTgt || f.mounts.some((x) => x.target === target)) target = `${base}-${n++}`;
          f.mounts.push({ source: d, target, ro: false });
          draw();
        }
      });
    }
    const rmMount = at("[data-mrm]");
    if (rmMount) {
      const idx = Number(rmMount.dataset.mrm);
      if (idx >= 0 && idx < f.mounts.length) {
        f.mounts.splice(idx, 1);
        draw();
      }
      return;
    }
    if (at("#n-file")) {
      return mPick("file", (x) => {
        if (x) {
          f.image = q("#n-img").value = x;
          const leaf = x.split(/[\\/]/).pop() || "";
          if (!f.touched) f.name = mFreeName(leaf.split(".")[0].replace(/[^A-Za-z0-9-]+/g, "-").replace(/^-+/, "") || "machine");
        }
        draw();
      });
    }
  });

  scrim.addEventListener("keydown", (e) => {
    const o = e.target.closest("[data-os]"), hb = e.target.closest("[data-home]"), i = e.target.closest(".nm-st input");
    if (hb && ["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End"].includes(e.key)) {
      e.preventDefault();
      const opts = H.map(([v]) => v);
      const cur = opts.indexOf(hb.dataset.home);
      const next = e.key === "Home" ? opts[0]
        : e.key === "End" ? opts[opts.length - 1]
        : opts[(cur + (e.key === "ArrowLeft" || e.key === "ArrowUp" ? -1 : 1) + opts.length) % opts.length];
      if (next && next !== f.home) { f.home = next; draw(); }
      q(`[data-home="${next}"]`)?.focus();
      return;
    }
    const d = { ArrowRight: 1, ArrowDown: 4, ArrowLeft: -1, ArrowUp: -4 }[e.key];
    if (!d) return;
    if (o) {
      e.preventDefault();
      const n = M_KINDS[(M_KINDS.indexOf(o.dataset.os) + d + M_KINDS.length) % M_KINDS.length];
      setOs(n); draw(); q(`[data-os="${n}"]`)?.focus();
    } else if (i && (e.key === "ArrowUp" || e.key === "ArrowDown")) {
      e.preventDefault();
      lim(i.closest("[data-k]").dataset.k, e.key === "ArrowUp" ? 1 : -1);
    }
  });

  scrim.querySelectorAll(".nm-st input").forEach((i) => {
    const k = i.closest("[data-k]").dataset.k;
    const uk = unitKey(k);
    const parse = () => {
      const m = i.value.trim().replace(",", ".").match(/^(\d+\.?\d*|\.\d+)\s*(mb?|gb?)?$/i);
      if (!m) return { n: NaN };
      if (k === "cpu") return { n: +m[1] };
      const u = m[2]
        ? (/^m/i.test(m[2]) ? "MB" : "GB")
        : f[uk] === "MB"
          ? "MB"
          : +m[1] >= M_LOW[k] && +m[1] * 1024 > have[k]
            ? "MB"
            : "GB";
      let n = Math.round(+m[1] * (u === "GB" ? 1024 : 1));
      if (u === "GB" && n > have[k] && +(have[k] / 1024).toFixed(2) === +m[1]) n = have[k];
      return { n, u };
    };
    const why = (n) => (isNaN(n) ? "Type a number" : n > have[k] ? (k === "disk" && !WIN && !LINUX ? `Only ${mMemSay(have.disk)} in VM disk (Settings → Resources)` : `Only ${k === "cpu" ? have.cpu : mMemSay(have[k])} available`) : n < M_LOW[k] ? `At least ${k === "cpu" ? M_LOW.cpu : mMemSay(M_LOW[k])}` : "");
    let typed = false;
    i.addEventListener("focus", () => i.select());
    i.addEventListener("input", () => {
      typed = true; editing[k] = true;
      const { n, u } = parse(), bad = why(n);
      clearTimeout(wait[k]); delete badLim[k];
      if (u) f[uk] = u;
      if (!bad) {
        f[k] = n;
        if (k === "disk") f.storagePinned = false;
      }
      draw();
      if (bad) { q("#n-go").disabled = true; wait[k] = setTimeout(() => { badLim[k] = bad; draw(); }, 900); }
    });
    i.addEventListener("blur", () => {
      if (!typed) return;
      typed = false; delete editing[k];
      const { n, u } = parse(); clearTimeout(wait[k]); delete badLim[k];
      if (why(n)) {
        if (!isNaN(n)) f[k] = Math.min(have[k], Math.max(M_LOW[k], n));
        if (k === "mem" || k === "disk") f[uk] = f[k] < 1024 ? "MB" : "GB";
        if (k === "disk" && !isNaN(n) && f.disk >= have.disk) f.storagePinned = false;
      } else if (u) {
        f[uk] = u;
      }
      i.value = show1(k); draw();
    });
  });

  q("#n-name").addEventListener("input", (e) => { f.name = e.target.value.trim(); f.touched = true; draw(); });
  q("#n-img").addEventListener("input", (e) => { f.image = e.target.value.trim(); draw(); });
  q("#n-ver").addEventListener("change", (e) => { f.ver = e.target.value; draw(); });
  q("#n-home").addEventListener("change", (e) => { if (e.target.value === "folder") return pickDir(); f.home = e.target.value; draw(); });
  q("#n-mu").addEventListener("change", (e) => { clearTimeout(wait.mem); delete badLim.mem; delete editing.mem; f.mu = f.picked = e.target.value; q("[data-k=mem] input").value = show1("mem"); draw(); });
  q("#n-du").addEventListener("change", (e) => { clearTimeout(wait.disk); delete badLim.disk; delete editing.disk; f.du = e.target.value; q("[data-k=disk] input").value = show1("disk"); draw(); });
  q("#n-rec").addEventListener("change", (e) => { if (e.target.value === "file") return pickRec(); f.recipe = e.target.value; f.setupScript = ""; draw(); });
  q("#n-mounts").addEventListener("input", (e) => {
    const inp = e.target.closest("[data-mtgt]");
    if (!inp) return;
    const idx = Number(inp.dataset.mtgt);
    if (f.mounts[idx]) { f.mounts[idx].target = inp.value.trim(); draw(); }
  });
  q("#n-mounts").addEventListener("change", (e) => {
    const ro = e.target.closest("[data-mro]");
    if (!ro) return;
    const idx = Number(ro.dataset.mro);
    if (f.mounts[idx]) { f.mounts[idx].ro = ro.checked; draw(); }
  });
  q("#n-sshagent").addEventListener("change", (e) => { f.sshAgent = e.target.checked; draw(); });
  q("#n-bridge").addEventListener("change", (e) => { f.hostBridge = e.target.checked; draw(); });
  q("#n-docker").addEventListener("change", (e) => { f.docker = e.target.checked; draw(); });
  q("#n-sys").addEventListener("change", (e) => { f.systemd = e.target.checked; draw(); });
  q("#n-intel")?.addEventListener("change", (e) => { f.intel = e.target.checked; draw(); });
  q("form").addEventListener("submit", (e) => {
    e.preventDefault();
    if (q("#n-go").disabled) return;
    const intel = f.intel || (f.distro !== "custom" && mVerOf(f.distro, f.ver).intel);
    const req = {
      name: f.name,
      distro: f.distro,
      home: f.home,
      folder: f.folder,
      drive: f.drive,
      mounts: f.mounts.map((m) => ({ source: m.source, target: m.target, ro: !!m.ro })),
      docker: f.docker,
      sshAgent: f.sshAgent,
      hostBridge: f.hostBridge,
      systemd: f.systemd,
      intel,
      cpus: f.cpu < have.cpu ? f.cpu : null,
      memmb: f.mem < have.mem ? f.mem : null,
      storagemb: (f.disk < have.disk || f.storagePinned) ? Math.round(f.disk) : null,
      recipe: f.recipe,
      setupScript: f.setupScript,
      provision: f.provision,
      image: img(),
      auto: f.autoStart,
      autoports: f.autoports,
    };
    close();
    mStartCreate(req);
  });

  setOs(f.distro); draw();
  if (f.distro === "custom") q("#n-img").focus();
  else { q("#n-name").focus(); q("#n-name").select(); }
}

/* ---- Events from the host ---- */
function mInSettingsEdit() {
  return ui.view === "machines" && mach.tab === "settings" && !!$("mset");
}

function machinesOn(e) {
  switch (e.type) {
    case "machineinfo":
      Object.assign(mach.info, {
        user: e.user || mach.info.user,
        uid: e.uid != null ? e.uid : mach.info.uid,
        hostHome: e.hostHome || mach.info.hostHome,
        ownHome: e.ownHome || mach.info.ownHome,
        hostDir: e.hostDir != null ? e.hostDir : mach.info.hostDir,
        diskPath: e.diskPath != null ? e.diskPath : mach.info.diskPath,
        wsl: e.wsl != null ? !!e.wsl : mach.info.wsl,
        arch: e.arch || mach.info.arch,
        cpus: e.cpus || mach.info.cpus,
        memMb: e.memMb || mach.info.memMb,
        diskMb: e.diskMb || mach.info.diskMb,
      });
      if (ui.view === "machines" && !mInSettingsEdit()) mRedraw();
      break;
    case "machineprogress": {
      const p = mach.pending.get(e.name);
      if (p) {
        p.busy = e.busy || "";
        p.pull = e.pull ?? null;
        if (ui.view === "machines" && !mInSettingsEdit()) render();
      }
      break;
    }
    case "machinefail": {
      const prev = mach.pending.get(e.name) || { name: e.name, distro: "custom", image: "", home: "host", folder: "", drive: "", systemd: false, intel: false, cpus: "", memmb: "", auto: true, ip: "", disk: 0 };
      mach.pending.set(e.name, {
        ...prev,
        state: "failed",
        busy: "",
        pull: null,
        fail: { s: e.s || "Failed", what: e.what || "Couldn't create machine", why: e.why || "", kind: e.kind || "other" },
      });
      if (ui.view === "machines" && (!mInSettingsEdit() || mach.open === e.name)) mRedraw();
      break;
    }
    case "machineready":
      mach.pending.delete(e.name);
      toast("ok", `${e.name} is ready`);
      if (ui.view === "machines" && (!mInSettingsEdit() || mach.open === e.name)) mRedraw();
      break;
    case "machineupdated":
      if (e.error) {
        if (e.oldName) {
          if (e.newId) {
            const curR = mach.restoring.get(e.oldName);
            const targetName = e.name || e.oldName;
            if (ui.containers.some((c) => c.Id === e.newId)) {
              mach.restoring.delete(e.oldName);
            } else if (curR) {
              curR.newId = e.newId;
              if (targetName !== e.oldName) {
                mach.restoring.set(targetName, curR);
                mach.restoring.delete(e.oldName);
              }
            }
            if (mach.open === e.oldName) {
              mach.open = targetName;
              mach.openId = e.newId;
              if (ui.detail && ui.detail.id !== e.newId) mResetDetail();
            }
          } else {
            mach.restoring.delete(e.oldName);
          }
        }
        toast("error", e.error);
        const btnEl = $("ms-save");
        if (btnEl) btnEl.disabled = false;
        if (ui.view === "machines") render();
      } else {
        const nextName = e.name || e.oldName;
        if (e.oldName && nextName && e.oldName !== nextName && mach.snapshots.has(e.oldName)) {
          mach.snapshots.set(nextName, mach.snapshots.get(e.oldName));
          mach.snapshots.delete(e.oldName);
        }
        if (e.oldName) {
          const curR = mach.restoring.get(e.oldName);
          if (e.newId) {
            if (ui.containers.some((c) => c.Id === e.newId)) {
              mach.restoring.delete(e.oldName);
            } else if (curR) {
              curR.newId = e.newId;
              if (nextName !== e.oldName) {
                mach.restoring.set(nextName, curR);
                mach.restoring.delete(e.oldName);
              }
            }
          } else {
            mach.restoring.delete(e.oldName);
          }
        }
        if (mach.open === e.oldName && nextName) {
          mach.open = nextName;
          if (e.newId) {
            mach.openId = e.newId;
            if (ui.detail && ui.detail.id !== e.newId) mResetDetail();
          }
        }
        if (ui.detail?.id) {
          if (mach._lastAutoports !== undefined) {
            const mp = mach.ports.get(ui.detail.id) || { auto: true, ports: [] };
            mp.auto = mach._lastAutoports;
            mach.ports.set(ui.detail.id, mp);
          }
          // Clear stale inspect so Settings rebuilds cleanly with fresh values and orig.
          ui.detail.info = null;
          mach.settingsVer += 1;
          send("inspect", { id: ui.detail.id });
        }
        mach._lastAutoports = undefined;
        toast("ok", "Saved");
        if (ui.view === "machines") render();
      }
      break;
    case "machineconfigloaded": {
      const cb = mach.pickCb;
      if (cb && cb.kind === "config") {
        mach.pickCb = null;
        cb.fn(e);
      }
      break;
    }
    case "machinepicked": {
      const cb = mach.pickCb;
      if (cb && cb.kind === e.kind) {
        mach.pickCb = null;
        cb.fn(e.path || null, !!e.fat);
      }
      break;
    }
    case "machineports":
      if (e.id) {
        mach.ports.set(e.id, { auto: e.auto !== false, ports: Array.isArray(e.ports) ? e.ports : [] });
        if (ui.view === "machines" && (mach.open || mach.openId) && !mInSettingsEdit()) render();
      }
      break;
    case "machinessh":
      mach.ssh = {
        enabled: !!e.enabled,
        hasCode: e.hasCode !== false,
        editors: Array.isArray(e.editors) ? e.editors : mach.ssh.editors,
      };
      if (e.error) toast("error", e.error);
      else if (e.opened) toast("ok", `Opening ${e.opened} in ${e.editor || "VS Code"}`);
      if (ui.view === "machines" && (mach.open || mach.openId) && mach.tab === "settings") {
        const box = $("ms-ssh");
        if (box) box.checked = mach.ssh.enabled;
      }
      break;
    case "machinesshask":
      mAskSshConsent(e.name, e.home || "/", true, e.editor || "code");
      break;
    case "machinesnapshots": {
      const mname = e.name;
      if (mname) {
        const prev = mach.snapshots.get(mname) || { loaded: false, busy: "", items: [] };
        const items = Array.isArray(e.snapshots) ? e.snapshots : prev.items;
        const curR = mach.restoring.get(mname);
        let nextBusy = e.action !== "restore" && curR ? prev.busy : "";
        if (e.action === "restore") {
          if (e.error || !e.newId || ui.containers.some((c) => c.Id === e.newId)) {
            mach.restoring.delete(mname);
            nextBusy = "";
          } else if (curR) {
            curR.newId = e.newId;
            nextBusy = prev.busy || "Restoring…";
          }
        }
        mach.snapshots.set(mname, { loaded: true, busy: nextBusy, items });
      }
      if (e.error) {
        toast("error", e.error);
      } else if (e.action === "create" && e.snap) {
        toast("ok", `Created snapshot ${e.snap}`);
      } else if (e.action === "delete" && e.snap) {
        toast("ok", `Deleted snapshot ${e.snap}`);
      } else if (e.action === "restore" && e.snap) {
        if (e.newId && mach.open === mname) {
          mach.openId = e.newId;
          if (ui.detail && ui.detail.id !== e.newId) mResetDetail();
        }
        toast("ok", `Restored ${mname} to ${e.snap}`);
      }
      if (ui.view === "machines" && (mach.open === mname || e.action === "restore")) render();
      break;
    }
    case "machineexported": {
      if (e.name) mach.exporting.delete(e.name);
      if (e.error) toast("error", e.error);
      else toast("ok", `Exported ${e.name}${e.size ? ` (${size(e.size)})` : ""}`);
      if (ui.view === "machines") render();
      break;
    }
  }
}

function machinesAfterEvent(e) {
  if (e.type === "vm") {
    if (e.cpus) mach.info.cpus = e.cpus;
    if (e.ceiling_mib) mach.info.memMb = e.ceiling_mib;
  }
  if (e.type === "share" && e.state) {
    if (e.machineId && e.machinePort) mach.shareStarting.delete(`${e.machineId}:${e.machinePort}`);
    else if (e.machineId) {
      for (const k of [...mach.shareStarting]) if (k.startsWith(`${e.machineId}:`)) mach.shareStarting.delete(k);
    }
  }
  if (e.type === "lists") {
    let clearedRestoring = false;
    for (const [rname, r] of [...mach.restoring]) {
      if (r?.newId && ui.containers.some((c) => c.Id === r.newId)) {
        mach.restoring.delete(rname);
        const s = mach.snapshots.get(rname);
        if (s?.busy) s.busy = "";
        if (mach.open === rname) {
          mach.openId = r.newId;
          if (ui.detail && ui.detail.id !== r.newId) mResetDetail();
        }
        clearedRestoring = true;
      }
    }
    // Keep pending entries while actively creating (busy) or failed so setup
    // progress and retry state are never prematurely dropped by a lists refresh.
    const nMach = $("n-machines");
    if (nMach) nMach.textContent = machinesCount() || "";
    if (clearedRestoring && ui.view === "machines") render();
  }
  if (ui.view === "machines" && mach.open && ["inspect", "listening", "share", "stats"].includes(e.type)) {
    if (e.type === "stats") return; // drawStats() already updated statsEl live
    render();
  }
}

/* ---- Click delegation for Machines ---- */
document.addEventListener("click", (ev) => {
  const b = ev.target.closest("[data-m]");
  const row = ev.target.closest("[data-mrow]");
  if (!b && !(row && !ev.target.closest(".ck, button, input, a"))) return;
  if (b?.disabled) return;
  ev.stopPropagation();
  if (b?.closest(".mmenu")) mach.closeMenu?.(false);
  if (!b) return openMachine(row.dataset.mrow, "overview", { drawer: false });
  const k = b.dataset.m;
  const m = mFindTarget(b.dataset.id, b.dataset.n);
  if (k === "new") return newMachine();
  if (k === "pick") return newMachine(b.dataset.n);
  if (k === "back") { machClose(); return render(); }
  if (k === "space") { prefs.tab = "storage"; return show("settings"); }
  if (!m) return;
  const keepSplit = typeof isSplitView === "function" && isSplitView("machines") && !inFullDetail("machines");
  if (k === "menu") return mMenu(b, m);
  if (k === "shell") return openMachine(m.name, "terminal", { drawer: keepSplit });
  if (k === "settings") return openMachine(m.name, "settings", { drawer: keepSplit });
  if (k === "snapshots") return openMachine(m.name, "snapshots", { drawer: keepSplit });
  if (k === "clone") return mCloneDialog(m);
  if (k === "export") return mExport(m);
  if (k === "snapnew") return mSnapCreateDialog(m);
  if (k === "snaprestore") return mSnapRestore(m, b.dataset.snap);
  if (k === "snapdelete") return mSnapDelete(m, b.dataset.snap);
  if (k === "logs") return openMachine(m.name, "logs", { drawer: keepSplit });
  if (k === "tab") return openMachine(m.name, b.dataset.tab, { drawer: keepSplit });
  if (k === "delete") return mDelete(m);
  if (k === "retry") return mRetry(m);
  if (k === "dismissfail") { mach.pending.delete(m.name); if (m.id) delete ui.startErr[m.id]; mRedraw(); return; }
  if (k === "extterm") return send("machineterminal", { name: m.name });
  if (k === "vscode") return send("machinessh", { value: { action: "vscode", name: m.name, home: mGuestHome(m) } });
  if (k === "editor") return send("machinessh", { value: { action: "editor", editor: b.dataset.ed || "code", name: m.name, home: mGuestHome(m) } });
  if (k === "finder") {
    if (!WIN && !LINUX && m.cname) return send("reveal", { name: m.cname, path: mGuestHome(m) });
    return openMachine(m.name, "files", { drawer: keepSplit });
  }
  if (k === "web") {
    const p = mPortsList(m).find((x) => x.web && x.to);
    if (p) send("open", { name: portHref({ PublicPort: p.to }) });
    return;
  }
  if (k === "pubport") {
    const port = Number(b.dataset.p);
    if (m.id && port) send("ports", { id: m.id, ports: [...(m.container?.Ports || []).filter((x) => x.PublicPort).map((x) => ({ container_port: x.PrivatePort, host_port: x.PublicPort, proto: x.Type || "tcp", host_ip: x.IP || "127.0.0.1" })), { container_port: port, host_port: port, proto: "tcp", host_ip: "127.0.0.1" }] });
    return;
  }
  if (k === "shareport") {
    const port = Number(b.dataset.p);
    const guestPort = Number(b.dataset.gp) || 0;
    const sid = b.dataset.sid;
    if (sid) {
      send("unshare", { id: String(sid) });
      return;
    }
    if (!port) return;
    const shItem = mShareForPort(m, port);
    if (shItem) send("unshare", { id: String(shItem.id) });
    else mShareStart(m, port, guestPort);
    return;
  }
  if (k === "start" || k === "stop" || k === "restart") return mAct(k, m);
}, true);
