"""Private destinations for local runs. The versioned summaries are historical evidence."""
import tempfile
from pathlib import Path

LOCAL = Path(__file__).resolve().parent / "results" / "local"


def new_run(kind):
    LOCAL.mkdir(parents=True, exist_ok=True)
    return Path(tempfile.mkdtemp(prefix=kind + ".", dir=LOCAL))
