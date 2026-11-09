"""The config UI's API: what the page relies on, against a file and against Redis."""

from pathlib import Path

import fakeredis
import httpx
import pytest
import yaml

from tokenjuggler.central import CentralConfig
from tokenjuggler.templates import TEMPLATES, read_template
from tokenjuggler.ui import create_app

ROOT = Path(__file__).parent.parent
ENV = {"OPENAI_API_KEY": "sk-x", "GOOGLE_AI_STUDIO_API_KEY": "k"}


def client(app):
    return httpx.AsyncClient(transport=httpx.ASGITransport(app=app), base_url="http://ui")


@pytest.mark.parametrize("name", list(TEMPLATES))
def test_every_template_is_a_valid_config(name):
    from tokenjuggler.settings import parse_config

    parse_config(read_template(name))


def test_the_repo_example_matches_the_packaged_full_template():
    assert (ROOT / "tokenjuggler.yaml.example").read_text() == read_template("full")


async def test_page_and_meta(tmp_path):
    async with client(create_app(config_path=str(tmp_path / "c.yaml"), environ=ENV)) as c:
        page = await c.get("/")
        assert page.status_code == 200 and "tokenjuggler config" in page.text
        meta = (await c.get("/api/meta")).json()
        assert meta["source"]["mode"] == "file"
        assert "vertex" in meta["enums"]["provider"] and "rpm" in meta["enums"]["limit"]
        assert set(meta["templates"]) == set(TEMPLATES)
        assert (await c.get("/api/config")).json()["exists"] is False


async def test_analyze_reports_routes_env_and_never_env_values(tmp_path):
    raw = yaml.safe_load(read_template("minimal"))
    async with client(create_app(config_path=str(tmp_path / "c.yaml"), environ=ENV)) as c:
        out = (await c.post("/api/analyze", json={"raw": raw})).json()
    assert out["ok"] is True
    assert {d["id"] for d in out["routable"]} == {"gpt-5.6-terra@openai", "gemini-3.8-flash@aistudio"}
    assert out["env"]["openai"]["api_key_env"] == {"var": "OPENAI_API_KEY", "set": True}
    assert "sk-x" not in str(out)  # values are never sent to the page
    assert "gpt-5.6-terra" in out["yaml"]


async def test_analyze_explains_errors(tmp_path):
    raw = yaml.safe_load(read_template("minimal"))
    raw["models"]["gpt-5.6-terra"]["deployments"][0]["account"] = "nope"
    raw["projects"] = {"a": {"reserve": 0.8}, "b": {"reserve": 0.5}}
    async with client(create_app(config_path=str(tmp_path / "c.yaml"))) as c:
        out = (await c.post("/api/analyze", json={"raw": raw})).json()
    assert out["ok"] is False
    assert any("unknown account" in e["msg"] for e in out["errors"])


async def test_missing_credentials_show_as_unroutable(tmp_path):
    raw = yaml.safe_load(read_template("minimal"))
    async with client(create_app(config_path=str(tmp_path / "c.yaml"), environ={})) as c:
        out = (await c.post("/api/analyze", json={"raw": raw})).json()
    assert out["ok"] and out["routable"] == []
    assert "OPENAI_API_KEY" in out["unavailable"]["gpt-5.6-terra@openai"]


async def test_parse_yaml_and_syntax_errors(tmp_path):
    async with client(create_app(config_path=str(tmp_path / "c.yaml"))) as c:
        ok = (await c.post("/api/parse", json={"yaml": read_template("central")})).json()
        assert ok["ok"] and ok["projects_split"]
        bad = await c.post("/api/parse", json={"yaml": "models: [unclosed"})
        assert bad.status_code == 422 and "syntax" in bad.json()["detail"]


async def test_save_keeps_text_verbatim_and_backs_up(tmp_path):
    path = tmp_path / "tokenjuggler.yaml"
    path.write_text("# old\n" + read_template("minimal"))
    text = "# my comment survives\n" + read_template("minimal")
    async with client(create_app(config_path=str(path))) as c:
        loaded = (await c.get("/api/config")).json()
        assert loaded["exists"] and loaded["yaml"].startswith("# old")
        saved = (await c.post("/api/save", json={"yaml": text})).json()
    assert path.read_text() == text
    assert Path(saved["backup"]).read_text().startswith("# old")


async def test_save_refuses_an_invalid_config(tmp_path):
    path = tmp_path / "tokenjuggler.yaml"
    async with client(create_app(config_path=str(path))) as c:
        r = await c.post("/api/save", json={"yaml": "accounts: {}\nmodels: {m: {family: nope}}"})
    assert r.status_code == 422 and not path.exists()


async def test_central_mode_loads_and_publishes():
    redis = fakeredis.FakeAsyncRedis(decode_responses=True)
    central = CentralConfig(redis, "tj")
    text = read_template("central")
    await central.push(text)
    async with client(create_app(central=central)) as c:
        meta = (await c.get("/api/meta")).json()
        assert meta["source"] == {"mode": "central", "path": None, "namespace": "tj", "version": 1}
        assert (await c.get("/api/config")).json()["version"] == 1
        changed = text.replace("max_wait_seconds: 30", "max_wait_seconds: 10")
        r = (await c.post("/api/push", json={"yaml": changed, "expected_version": 1})).json()
        assert r == {"version": 2, "changed": True}
        stale = await c.post("/api/push", json={"yaml": text, "expected_version": 1})
        assert stale.status_code == 409  # someone (we) published v2 meanwhile
        assert (await c.post("/api/save", json={"yaml": text})).status_code == 400


async def test_runtime_shows_active_waiting_usage_and_worker_versions():
    import asyncio

    from tests.conftest import ENV, make_registry
    from tokenjuggler import TokenJuggler
    from tokenjuggler.adapters import AdapterResult
    from tokenjuggler.limiter import RedisBackend
    from tokenjuggler.settings import WireApi
    from tokenjuggler.types import Usage

    redis = fakeredis.FakeAsyncRedis(decode_responses=True)
    central = CentralConfig(redis, "tj")
    reg = make_registry(headroom=1, projects={"p": {
        "tasks": {"x": {"limits": {"max_concurrent": 1}}}}})
    await central.push(yaml.safe_dump(reg.config.model_dump(mode="json")))
    entered, release = asyncio.Event(), asyncio.Event()

    class Adapter:
        async def call(self, dep, request):
            entered.set()
            await release.wait()
            return AdapterResult(text="ok", usage=Usage(1, 1))

        async def close(self):
            pass

    adapter = Adapter()
    tj = await TokenJuggler.connect("redis://unused", backend=RedisBackend(redis), environ=ENV,
        project="p", refresh_seconds=0, adapters={api: adapter for api in WireApi})
    first = asyncio.create_task(tj.generate("m", "secret prompt", task_id="x", job_id="first",
                                           max_output_tokens=1))
    await entered.wait()
    second = asyncio.create_task(tj.generate("m", "another secret", task_id="x", job_id="second",
                                            max_output_tokens=1))
    await asyncio.sleep(0.05)
    async with client(create_app(central=central)) as c:
        data = (await c.get("/api/runtime")).json()
        assert len(data["active"]) == len(data["waiting"]) == 1
        assert data["active"][0]["task_id"] == "x"
        assert "secret" not in str(data)
        assert data["published_version"] == 1
        assert data["workers"][0]["config_version"] == 1
        assert not data["workers"][0]["stale"]
        assert (await c.get("/api/runtime?project=other")).json()["active"] == []
        changed = reg.config.model_dump(mode="json")
        changed["defaults"]["max_output_tokens"] = 2
        await central.push(yaml.safe_dump(changed))
        assert (await c.get("/api/runtime")).json()["workers"][0]["stale"]
        release.set()
        await asyncio.gather(first, second)
        data = (await c.get("/api/runtime")).json()
        assert data["active"] == data["waiting"] == []
        assert sum(r["requests"] for r in data["usage"]) == 2
        assert sum(r["requests"] for r in data["task_usage"]) == 2
        assert data["workers"][0]["config_version"] == 2
    await tj.aclose()
    assert await tj.backend.observations("{tj}:runtime:workers") == []


async def test_local_ui_explains_missing_shared_runtime(tmp_path):
    path = tmp_path / "c.yaml"
    path.write_text(read_template("minimal"))
    async with client(create_app(config_path=str(path), environ={})) as c:
        data = (await c.get("/api/runtime")).json()
        assert not data["available"] and "same Redis" in data["reason"]


async def test_task_policy_validation_and_management_guide_are_available():
    raw = yaml.safe_load(read_template("central"))
    raw["projects"]["search-svc"]["tasks"]["unlimited"] = {}
    async with client(create_app(environ={})) as c:
        analyzed = (await c.post("/api/analyze", json={"raw": raw})).json()
        assert analyzed["ok"]
        assert "unlimited: {}" in analyzed["yaml"]
        raw["projects"]["search-svc"]["tasks"]["unlimited"] = {"reserve": {"rpm": 151}}
        invalid = (await c.post("/api/analyze", json={"raw": raw})).json()
        assert not invalid["ok"] and any("reserves" in e["msg"] for e in invalid["errors"])
        docs = (await c.get("/api/docs")).json()
        assert any(d["slug"] == "management-and-deployment" for d in docs)
        guide = (await c.get("/api/docs/management-and-deployment")).json()
        assert "Configure task budgets" in guide["html"]
