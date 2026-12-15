"""Fake model used only to self-test the simulator."""
import time


class Adapter:
    name = "dummy"

    def __init__(self, num_threads):
        pass

    def transcribe(self, audio):
        time.sleep(len(audio) / 16000 * 0.05)
        return "深掘りFMの第136回です"

    def info(self):
        return {"runtime": "none"}
