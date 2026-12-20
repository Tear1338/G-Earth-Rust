# __TITLE__

__DESCRIPTION__

> Unofficial fan project for G-Earth-Rust, not affiliated with or endorsed by Sulake Oy.
> Using packet interceptors violates the game's Terms of Service.

## Requirements

- Python 3.11+
- `g-python==0.1.6`
- [G-Earth-Rust](https://github.com/Tear1338/G-Earth-Rust)

## Install & Run

```bash
python -m pip install -e .
python -m __PKG__ -p 9092
```

Or install permanently in G-Earth-Rust (`Extensions` -> `Install`, pointing to this folder's `command.txt`), then restart G-Earth-Rust and reconnect your client.

## Commands

- `!ping` — replies locally via a client-only whisper bubble (no server traffic).

## Tests

```bash
python -m unittest discover -s tests
```
