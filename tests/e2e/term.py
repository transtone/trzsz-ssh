"""Screen model for the e2e harness.

zellij renders into a terminal we drive through a ConPTY; `pyte` is a VT parser
that can rebuild what the outer terminal should show, which is the only way to
assert on layout (status bar row, duplicated lines) without a human looking at
the screen.
"""

import pyte
from pyte import screens

# zellij queries the terminal it runs on (DSR / DA / kitty keyboard) and pyte's
# handlers reject the `private=True` keyword those queries arrive with. Wrapping
# every CSI handler keeps parsing alive; the answers themselves do not matter for
# the assertions here.
for _name in dir(screens.Screen):
    if _name.startswith("_"):
        continue
    _fn = getattr(screens.Screen, _name)
    if not callable(_fn):
        continue

    def _wrap(fn=_fn):
        def inner(self, *args, **kwargs):
            try:
                return fn(self, *args, **kwargs)
            except TypeError:
                return None

        return inner

    setattr(screens.Screen, _name, _wrap())


def render(chunks, cols, rows):
    """Rebuild the terminal screen from the bytes the app wrote."""
    screen = pyte.Screen(cols, rows)
    stream = pyte.Stream(screen)
    stream.feed("".join(chunks))
    return screen
