# An assistive technology's side, for tests/atspi.rs (a copy of scaena's
# tests/limen/atspi.py): finds the application, or a window, by name on the
# AT-SPI bus (the private one the test set up) and
#   tree          prints its tree as JSON lines: depth, role, name, states,
#                 text (a node's text, and its length), value, screen box
#   press NAME    does the first action of the node with that name
#   focus         prints "listening", then the name of the first node that
#                 gets the focus (object:state-changed:focused) within 10 s
#   windows       prints the application's windows as JSON lines: name, role
#   listen        registers an event listener (as a screen reader does),
#                 prints "listening", and stays until killed
import json, sys, time
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib

def app(name):
    # The application by its name, or the window that has that name: a process
    # with several scenes (`scaena host`) is one application with a window each.
    for _ in range(100):
        d = Atspi.get_desktop(0)
        for i in range(d.get_child_count()):
            a = d.get_child_at_index(i)
            if a is None:
                continue
            if a.get_name() == name:
                return a
            for j in range(a.get_child_count()):
                w = a.get_child_at_index(j)
                if w is not None and w.get_name() == name:
                    return w
        time.sleep(0.1)
    sys.exit("no application " + name)

def walk(o, depth, out):
    s = o.get_state_set()
    states = [n for n, t in (("focused", Atspi.StateType.FOCUSED), ("focusable", Atspi.StateType.FOCUSABLE), ("enabled", Atspi.StateType.ENABLED), ("checked", Atspi.StateType.CHECKED)) if s.contains(t)]
    n = {"depth": depth, "role": o.get_role_name(), "name": o.get_name(), "description": o.get_description() or "", "states": states}
    t = o.get_text_iface()
    if t is not None:
        n["chars"] = t.get_character_count()
        n["text"] = t.get_text(0, -1)
    v = o.get_value_iface()
    if v is not None:
        n["value"] = v.get_current_value()
    c = o.get_component_iface()
    if c is not None:
        e = c.get_extents(Atspi.CoordType.SCREEN)
        w = c.get_extents(Atspi.CoordType.WINDOW)
        n["screen"] = [e.x, e.y, e.width, e.height]
        n["window"] = [w.x, w.y, w.width, w.height]
    out.append(n)
    for i in range(o.get_child_count()):
        walk(o.get_child_at_index(i), depth + 1, out)

def find(o, name):
    if o.get_name() == name:
        return o
    for i in range(o.get_child_count()):
        r = find(o.get_child_at_index(i), name)
        if r is not None:
            return r
    return None

what = sys.argv[2]
if what == "listen":
    loop = GLib.MainLoop()
    listener = Atspi.EventListener.new(lambda e: None)
    listener.register("object:state-changed:focused")
    print("listening", flush=True)
    loop.run()
    sys.exit(0)
if what == "windows":
    # The application by name, and its windows; none (yet) is said as nothing.
    d = Atspi.get_desktop(0)
    for i in range(d.get_child_count()):
        a = d.get_child_at_index(i)
        if a is not None and a.get_name() == sys.argv[1]:
            for j in range(a.get_child_count()):
                w = a.get_child_at_index(j)
                if w is not None:
                    print(json.dumps({"name": w.get_name(), "role": w.get_role_name()}))
    sys.exit(0)
a = app(sys.argv[1])
if what == "tree":
    out = []
    walk(a, 0, out)
    for n in out:
        print(json.dumps(n))
elif what == "press":
    node = find(a, sys.argv[3])
    if node is None:
        sys.exit("no node " + sys.argv[3])
    act = node.get_action_iface()
    print("actions", [act.get_action_name(i) for i in range(act.get_n_actions())])
    print("done", act.do_action(0))
elif what == "focus":
    loop = GLib.MainLoop()
    def heard(e):
        if e.detail1 == 1:
            print("focused", e.source.get_name(), e.source.get_role_name(), flush=True)
            loop.quit()
    listener = Atspi.EventListener.new(heard)
    listener.register("object:state-changed:focused")
    print("listening", flush=True)
    GLib.timeout_add_seconds(10, loop.quit)
    loop.run()
