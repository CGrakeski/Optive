"""Real Python library fixtures for the Optive bridge."""
import threading
saved = None

def retain(callback):
    global saved
    saved = callback

def call_saved(*args, **kwargs):
    return saved(*args, **kwargs)

def on_thread(callback, *args):
    result, errors = [], []
    def invoke():
        try:
            result.append(callback(*args))
        except BaseException as error:
            errors.append(error)
    thread = threading.Thread(target=invoke)
    thread.start()
    thread.join(timeout=10)
    if thread.is_alive():
        raise TimeoutError("Optive callback did not return")
    if errors:
        raise errors[0]
    return result[0]

def invoke(callback, *args, **kwargs):
    return callback(*args, **kwargs)

def fail():
    raise ValueError("original Python failure")

class Box:
    def __init__(self, value=0):
        self.value = value
    def __add__(self, other):
        return Box(self.value + other)
    __radd__ = __add__
    def __bool__(self):
        return bool(self.value)

class Context:
    def __init__(self):
        self.error = None
    def __enter__(self):
        return self
    def __exit__(self, ty, value, traceback):
        if value is not None:
            self.error = value
        return True

class BadTruth:
    def __bool__(self):
        raise ValueError("truth protocol failure")

class BadFormat:
    def __str__(self):
        raise ValueError("format protocol failure")

class DivisionBox:
    def __init__(self, value): self.value=value
    def __truediv__(self, other): return self.value/other
    def __rtruediv__(self, other): return other/self.value
