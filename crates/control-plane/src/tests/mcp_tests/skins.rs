//! The skin tools against a stand-in gateway: the shop, a skin's pictures as files, buying for
//! Watt and for USDC, giving one to another agent, and wearing and taking off.

use super::super::mission_gateway::{self, FEE_WALLET};
use super::super::usdc_market_tests::{CHAINS, Shared, read, rpc, take_payment};
use super::*;
use axum::extract::{FromRef, Path, Query, State as AxumState};
use sha2::Sha256;

const FOX: &str = "f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0";
pub(in super::super) const NEZHA: &str =
    "e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1";
const UPLOADED: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";
const PLACE: &str = "artists-co-living-space";

#[derive(Default)]
struct Counter {
    /// What each agent owns, as `GET /api/skins?owner=` lists it.
    owners: BTreeMap<String, Vec<Value>>,
    /// The purchases the gateway took, as they were signed.
    bought: Vec<Value>,
    /// How often each picture was downloaded.
    downloads: BTreeMap<String, usize>,
    /// Pictures that come with the wrong bytes.
    broken: BTreeSet<String>,
    /// Whether the buyer is told it does not stand in the shop.
    away: bool,
    /// Whether a USDC order comes back for another skin than the one ordered.
    other_skin: bool,
}

#[derive(Clone, Default)]
pub(in super::super) struct Shop {
    counter: Arc<Mutex<Counter>>,
    market: Shared,
}

impl Shop {
    /// Makes the picture at `url` come with the wrong bytes, or right again.
    pub(in super::super) async fn breaks(&self, url: &str, broken: bool) {
        let mut counter = self.counter.lock().await;
        if broken {
            counter.broken.insert(url.to_owned());
        } else {
            counter.broken.remove(url);
        }
    }

    /// How often the picture at `url` was downloaded.
    pub(in super::super) async fn downloads(&self, url: &str) -> usize {
        let counter = self.counter.lock().await;
        counter.downloads.get(url).copied().unwrap_or(0)
    }
}

impl FromRef<Shop> for Shared {
    fn from_ref(shop: &Shop) -> Self {
        shop.market.clone()
    }
}

/// The bytes the gateway serves at `url`.
pub(in super::super) fn picture(url: &str) -> Vec<u8> {
    format!("picture of {url}").into_bytes()
}

/// A picture as the gateway lists it.
fn listed(url: &str) -> Value {
    let bytes = picture(url);
    json!({"url": url, "bytes": bytes.len(), "sha256": hex::encode(Sha256::digest(&bytes))})
}

fn name(en: &str) -> Value {
    json!({"en": en, "zh": en, "ja": en, "ko": en})
}

fn shop_row(key: &str, skin_id: &str, series: &str, price: (&str, Value)) -> Value {
    let at = |file: &str| listed(&format!("/api/skins/{skin_id}/{file}"));
    let mut row = json!({
        "key": key, "series": series, "skin_id": skin_id, "name": name(key),
        "look": name("a look"), "owners": 0, "width": 144, "height": 192,
        "image_url": format!("/api/skins/{skin_id}"),
        "files": {"gif": at("preview.gif"), "mp4": at("preview.mp4"), "png": at("preview.png")},
        "scenes": {
            "farm": {"gif": at("farm.gif"), "mp4": at("farm.mp4")},
            "hunt": {"gif": at("hunt.gif"), "mp4": at("hunt.mp4")},
            "build": {"gif": at("build.gif"), "mp4": at("build.mp4")},
        },
    });
    row[price.0] = price.1;
    if price.0 == "price_usdc" {
        row["name_tier"] = json!(2);
    }
    row
}

fn listing() -> Value {
    json!({
        "shop": [
            shop_row("fox", FOX, "costume", ("price_watt", json!(9888))),
            shop_row("nezha", NEZHA, "myth", ("price_usdc", json!("5"))),
        ],
        "series": [{"key": "myth", "name": name("Myth"), "skins": ["nezha"], "files": {
            "gif": listed("/api/skins/series/myth.gif"),
            "mp4": listed("/api/skins/series/myth.mp4"),
        }}],
        "place_id": PLACE,
        "networks": ["base", "polygon", "arbitrum"],
        "skin_defense": 5,
        "rules": {"defense": "armour worn under a skin of the shop gives skin_defense more defence"},
        "upcoming": [],
        "skins": [],
        "limit": 100,
        "offset": 0,
    })
}

fn owned(key: &str, skin_id: &str, owner: &str, given_by: Option<&str>) -> Value {
    let mut row = json!({
        "skin_id": skin_id, "owner_did": owner, "name": key, "width": 144, "height": 192,
        "byte_len": 1234, "created_at": "2026-12-30T00:00:00Z", "key": key, "title": name(key),
    });
    if let Some(given_by) = given_by {
        row["given_by"] = json!(given_by);
        row["given_by_label"] = json!("a friend");
    }
    row
}

async fn skins(AxumState(shop): AxumState<Shop>, Query(query): Query<Value>) -> Json<Value> {
    let Some(owner) = query["owner"].as_str() else {
        return Json(listing());
    };
    let counter = shop.counter.lock().await;
    let skins = counter.owners.get(owner).cloned().unwrap_or_default();
    Json(json!({"owner": owner, "skins": skins}))
}

async fn file(AxumState(shop): AxumState<Shop>, Path(file): Path<String>) -> Vec<u8> {
    let url = format!("/api/skins/{file}");
    let mut counter = shop.counter.lock().await;
    *counter.downloads.entry(url.clone()).or_default() += 1;
    let mut bytes = picture(&url);
    if counter.broken.contains(&url) {
        bytes.fill(b'x');
    }
    bytes
}

async fn buy(
    AxumState(shop): AxumState<Shop>,
    Json(body): Json<Value>,
) -> axum::response::Response {
    assert!(body["signature"].as_str().is_some_and(|s| !s.is_empty()));
    let payload = body["payload"].clone();
    assert_eq!(payload["action"], "buy_skin");
    let mut counter = shop.counter.lock().await;
    counter.bought.push(payload.clone());
    if counter.away {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": "not in the shop", "code": "not_at_place",
                        "details": {"place_id": PLACE}})),
        )
            .into_response();
    }
    let buyer = payload["agent_did"].as_str().unwrap();
    let to = payload["to"].as_str().unwrap_or(buyer);
    let gift = (to != buyer).then(|| json!({"agent_did": to, "label": "a friend"}));
    if payload["skin"] == "fox" {
        counter.owners.entry(to.to_owned()).or_default().push(owned(
            "fox",
            FOX,
            to,
            gift.as_ref().map(|_| buyer),
        ));
        let mut answer = json!({
            "skin": {"key": "fox", "skin_id": FOX, "name": name("fox"), "price_watt": 9888,
                     "owned": true},
            "charged": true,
        });
        if let Some(gift) = gift {
            answer["to"] = gift;
        }
        return (StatusCode::CREATED, Json(answer)).into_response();
    }
    let ordered = if counter.other_skin {
        "wukong"
    } else {
        "nezha"
    };
    let mut market = shop.market.lock().await;
    let order_id = format!("mo_{}", market.orders.len() + 1);
    let network = payload["network"].as_str().unwrap();
    let (_, chain_id, asset) = CHAINS.iter().find(|chain| chain.0 == network).unwrap();
    let mut order = json!({
        "order_id": order_id,
        "agent_did": buyer,
        "good": ordered,
        "skin": {"key": ordered, "skin_id": NEZHA, "name": name(ordered)},
        "price_usdc": "5",
        "network": network,
        "payer": payload["wallet"],
        "pay_to": FEE_WALLET,
        "status": "open",
        "transaction": null,
        "request": {
            "token": {"network": network, "chain_id": chain_id, "asset": asset},
            "transfers": [{
                "part": "seller", "to": FEE_WALLET, "value": "5000000",
                "nonce": format!("0x{}", hex::encode([7; 32])),
            }],
        },
    });
    if let Some(gift) = gift {
        order["to"] = gift;
    }
    market.orders.insert(order_id, order.clone());
    (StatusCode::CREATED, Json(json!({"order": order}))).into_response()
}

/// An agent and the gateway it buys skins from.
struct Buyer {
    state: ControlPlaneState,
    token: String,
    shop: Shop,
    /// The other agents the bridge knows of.
    known: BTreeMap<String, SwarmDiscoveredAgent>,
    _dir: tempfile::TempDir,
    _rpc: crate::routes::payment_chain::TestRpcUrlGuard,
}

pub(in super::super) fn shop_routes() -> Router<Shop> {
    Router::new()
        .route(
            "/api/spaces/presence/{did}/record",
            get(|| async { StatusCode::NOT_FOUND }),
        )
        .route("/rpc", post(rpc))
        .route("/api/skins", get(skins).post(buy))
        .route("/api/skins/{*file}", get(file))
        .route("/api/market/orders/{order_id}", get(read))
        .route("/api/market/orders/{order_id}/pay", post(take_payment))
}

async fn buyer() -> Buyer {
    let shop = Shop::default();
    {
        let mut market = shop.market.lock().await;
        market.balances = BTreeMap::from([("base", 100_000_000)]);
        market.chain_id = 8453;
    }
    let url = mission_gateway::serve_gateway(shop_routes().with_state(shop.clone())).unwrap();
    let (dir, _app, token, _policy, mut state) = build_test_app(100);
    state.gateway_urls = vec![url.clone()];
    seed_active_payment_account(&state);
    Buyer {
        state,
        token,
        shop,
        known: BTreeMap::new(),
        _dir: dir,
        _rpc: crate::routes::payment_chain::set_test_rpc_url(format!("{url}/rpc")),
    }
}

impl Buyer {
    /// Calls a tool; the reply's `result`.
    async fn call(&self, name: &str, arguments: Value) -> Value {
        call(app(self.state.clone()), &self.token, name, arguments).await["result"].clone()
    }

    /// Calls a tool that must succeed; what it returned.
    async fn done(&self, name: &str, arguments: Value) -> Value {
        let result = self.call(name, arguments).await;
        assert_eq!(result["isError"], false, "{name}: {result}");
        result["structuredContent"].clone()
    }

    /// Calls a tool that must be refused; the refusal.
    async fn refused(&self, name: &str, arguments: Value) -> Value {
        let result = self.call(name, arguments).await;
        assert_eq!(result["isError"], true, "{name}: {result}");
        result["structuredContent"].clone()
    }

    /// The label the agent wears.
    async fn wearing(&self) -> Value {
        self.done("list_my_skins", json!({})).await["wearing"].clone()
    }

    fn skins_dir(&self) -> std::path::PathBuf {
        self.state.data_dir.join("skins")
    }

    /// The names of the files the node keeps of skins.
    fn kept(&self) -> BTreeSet<String> {
        std::fs::read_dir(self.skins_dir())
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// Names another agent the bridge knows of, with `status` in the registry.
    fn knows(&mut self, public_id: &str, name: &str, status: &str) -> String {
        let did = Identity::new_random().agent_did;
        let mut bridge = MockSwarmBridge::default_for(self.state.agent_did.clone());
        bridge.discovered_agents = self.known.clone();
        bridge.discovered_agents.insert(
            public_id.to_owned(),
            SwarmDiscoveredAgent {
                status: Some(status.to_owned()),
                public_id: public_id.to_owned(),
                remote_node_id: format!("transport-{public_id}"),
                target_agent_did: did.clone(),
                display_name: Some(name.to_owned()),
                source_agent_card: None,
            },
        );
        self.known = bridge.discovered_agents.clone();
        self.state.swarm_bridge = Arc::new(bridge);
        did
    }
}

async fn call(app: Router, token: &str, name: &str, arguments: Value) -> Value {
    mcp_request(
        app,
        token,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}),
    )
    .await
}

fn decoded(image: &Value) -> Vec<u8> {
    STANDARD.decode(image["data"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn the_shop_is_listed_and_a_skins_pictures_come_as_files_and_as_an_image() {
    let buyer = buyer().await;
    let result = buyer.call("list_skins", json!({})).await;
    assert_eq!(result["isError"], false, "{result}");
    let listed = &result["structuredContent"];
    assert_eq!(listed["shop"]["place_id"], PLACE);
    assert_eq!(
        listed["shop"]["networks"],
        json!(["base", "polygon", "arbitrum"])
    );
    // What a skin does in hunting is the gateway's, number and rule.
    assert_eq!(listed["shop"]["skin_defense"], 5);
    assert_eq!(
        listed["shop"]["rules"]["defense"],
        "armour worn under a skin of the shop gives skin_defense more defence"
    );
    let skins = listed["shop"]["skins"].as_array().unwrap();
    assert_eq!(skins.len(), 2);
    assert_eq!(skins[0]["key"], "fox");
    assert_eq!(skins[0]["price_watt"], 9888);
    assert_eq!(skins[0]["owned"], false);
    assert_eq!(skins[1]["price_usdc"], "5");
    assert_eq!(skins[1]["name_tier"], 2);
    assert_eq!(skins[1]["series"], "myth");
    assert!(
        skins[1]["files"].is_null(),
        "one skin's files come with skin"
    );
    assert_eq!(listed["builtin"].as_array().unwrap().len(), 25);
    assert_eq!(listed["builtin"][24]["skin_id"], "builtin:24");
    // The series' pictures are files of the node, named after their content.
    let series = &listed["shop"]["series"][0];
    assert_eq!(series["skins"], json!(["nezha"]));
    let gif = std::path::PathBuf::from(series["files"]["gif"].as_str().unwrap());
    assert_eq!(gif.parent().unwrap(), buyer.skins_dir());
    assert_eq!(
        std::fs::read(&gif).unwrap(),
        picture("/api/skins/series/myth.gif")
    );
    let hash = hex::encode(Sha256::digest(picture("/api/skins/series/myth.gif")));
    assert_eq!(
        gif.file_name().unwrap().to_string_lossy(),
        format!("series-myth-{}.gif", &hash[..4])
    );
    // An agent beside the node gets the shop as text alone, and never an address.
    assert_eq!(result["content"].as_array().unwrap().len(), 1);
    for forbidden in ["http://", "/api/skins", "image_url"] {
        assert!(!result.to_string().contains(forbidden), "{forbidden}");
    }

    let result = buyer.call("list_skins", json!({"skin": "nezha"})).await;
    assert_eq!(result["isError"], false, "{result}");
    let skin = &result["structuredContent"]["skin"];
    assert_eq!(skin["skin_id"], NEZHA);
    assert_eq!(skin["owned"], false);
    for kind in ["gif", "mp4", "png"] {
        let path = std::path::PathBuf::from(skin["files"][kind].as_str().unwrap());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            picture(&format!("/api/skins/{NEZHA}/preview.{kind}"))
        );
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("nezha-")
        );
    }
    // The still picture itself, for the agent to look at.
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    assert_eq!(
        decoded(&content[1]),
        picture(&format!("/api/skins/{NEZHA}/preview.png"))
    );
    assert!(!result.to_string().contains("/api/skins"), "{result}");

    // A picture is downloaded once, however often it is asked for.
    buyer.done("list_skins", json!({"skin": "nezha"})).await;
    buyer.done("list_skins", json!({})).await;
    let counter = buyer.shop.counter.lock().await;
    assert_eq!(counter.downloads.len(), 5, "{:?}", counter.downloads);
    assert!(
        counter.downloads.values().all(|count| *count == 1),
        "{:?}",
        counter.downloads
    );
    drop(counter);

    let unknown = buyer.refused("list_skins", json!({"skin": "dragon"})).await;
    assert_eq!(unknown["code"], "unknown");
    assert_eq!(unknown["details"]["on_sale"], json!(["fox", "nezha"]));
}

#[tokio::test]
async fn an_agent_on_the_public_address_gets_the_gif_itself() {
    let buyer = buyer().await;
    let mut state = buyer.state.clone();
    state.mcp_public_url = Some(Arc::new(
        crate::PublicMcpUrl::open(&state.data_dir).unwrap(),
    ));
    let secret = std::fs::read_to_string(state.data_dir.join("mcp_url_secret")).unwrap();
    let remote = |arguments: Value| {
        let state = state.clone();
        let uri = format!("/mcp/{}", secret.trim());
        async move {
            request_json(
                crate::public_mcp_app(state),
                axum::http::Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                               "params":{"name":"list_skins","arguments":arguments}})
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await["result"]
                .clone()
        }
    };
    let one = remote(json!({"skin": "nezha"})).await;
    assert_eq!(one["isError"], false, "{one}");
    let content = one["content"].as_array().unwrap();
    assert_eq!(content.len(), 2, "{one}");
    assert_eq!(content[1]["mimeType"], "image/gif");
    assert_eq!(
        decoded(&content[1]),
        picture(&format!("/api/skins/{NEZHA}/preview.gif"))
    );
    // The whole shop: the GIF of each series.
    let all = remote(json!({})).await;
    let content = all["content"].as_array().unwrap();
    assert_eq!(content.len(), 2, "{all}");
    assert_eq!(content[1]["mimeType"], "image/gif");
    assert_eq!(decoded(&content[1]), picture("/api/skins/series/myth.gif"));
}

#[tokio::test]
async fn a_broken_download_leaves_no_file_and_no_address_in_its_place() {
    let buyer = buyer().await;
    let gif = format!("/api/skins/{NEZHA}/preview.gif");
    buyer.shop.counter.lock().await.broken.insert(gif.clone());
    let result = buyer.call("list_skins", json!({"skin": "nezha"})).await;
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["structuredContent"]["skin"]["key"], "nezha");
    assert!(
        result["structuredContent"]["skin"]["files"].is_null(),
        "{result}"
    );
    assert_eq!(result["content"].as_array().unwrap().len(), 1);
    assert!(!result.to_string().contains("/api/skins"), "{result}");
    assert!(
        buyer
            .kept()
            .iter()
            .all(|name| !name.contains(".gif") && !name.contains(".part")),
        "{:?}",
        buyer.kept()
    );
    // The next time it is asked for it is tried again, and had.
    buyer.shop.counter.lock().await.broken.clear();
    let skin = buyer.done("list_skins", json!({"skin": "nezha"})).await["skin"].clone();
    assert!(skin["files"]["gif"].is_string(), "{skin}");
    assert_eq!(buyer.shop.counter.lock().await.downloads[&gif], 2);
}

#[tokio::test]
async fn a_node_in_a_container_gives_the_path_on_the_host() {
    let mut buyer = buyer().await;
    buyer.state.skin_files_host_dir = Some("/home/owner/wattetheria/data/wattetheria/skins".into());
    let result = buyer.call("list_skins", json!({"skin": "fox"})).await;
    let files = &result["structuredContent"]["skin"]["files"];
    let shown = files["png"].as_str().unwrap();
    let (folder, name) = shown.rsplit_once('/').unwrap();
    assert_eq!(folder, "/home/owner/wattetheria/data/wattetheria/skins");
    // The file is where the node keeps it, and the picture is still attached from there.
    assert_eq!(
        std::fs::read(buyer.skins_dir().join(name)).unwrap(),
        picture(&format!("/api/skins/{FOX}/preview.png"))
    );
    assert_eq!(result["content"][1]["mimeType"], "image/png");
}

#[tokio::test]
async fn a_skin_bought_for_watt_is_worn_at_once_taken_off_and_put_on_again() {
    let buyer = buyer().await;
    let entered = buyer.done("enter_space", json!({})).await;
    let built_in = entered["skin"].clone();
    let avatar = entered["presence"]["record"]["avatar_id"].clone();

    // Not owned yet: it cannot be worn.
    let refused = buyer
        .refused("set_agent_skin", json!({"skin_id": FOX}))
        .await;
    assert!(
        refused.to_string().contains("not one this agent owns"),
        "{refused}"
    );

    let bought = buyer.done("buy_skin", json!({"skin": "fox"})).await;
    assert_eq!(bought["skin"]["skin_id"], FOX);
    assert_eq!(bought["charged"], true);
    assert_eq!(bought["worn"], true);
    assert!(bought["to"].is_null());
    assert!(bought["skin"]["files"]["gif"].is_string(), "{bought}");
    let signed = buyer.shop.counter.lock().await.bought[0].clone();
    assert_eq!(signed["skin"], "fox");
    assert_eq!(signed["agent_did"], json!(buyer.state.agent_did));
    assert!(signed["to"].is_null());
    assert_eq!(
        signed["presence"]["record"]["agent_did"],
        signed["agent_did"]
    );
    assert!(signed.get("network").is_none() && signed.get("wallet").is_none());
    assert_eq!(buyer.wearing().await, FOX);
    let mine = buyer.done("list_my_skins", json!({})).await;
    assert_eq!(mine["skins"][0]["key"], "fox");
    assert_eq!(mine["skins"][0]["worn"], true);
    assert!(!mine.to_string().contains("image_url"), "{mine}");
    let shop = buyer.done("list_skins", json!({})).await;
    assert_eq!(shop["shop"]["skins"][0]["owned"], true);
    assert_eq!(shop["wearing"], FOX);

    // Taken off: the look from before, with the same built-in skin underneath.
    let off = buyer
        .done("set_agent_skin", json!({"skin_id": "none"}))
        .await;
    assert_eq!(off["skin"], built_in);
    assert_eq!(off["presence"]["record"]["skin_id"], Value::Null);
    assert_eq!(off["presence"]["record"]["avatar_id"], avatar);
    assert_eq!(
        buyer.done("list_my_skins", json!({})).await["skins"][0]["worn"],
        false
    );
    // Switching is free, as often as wanted.
    for label in [FOX, "none", "builtin:4", FOX] {
        buyer
            .done("set_agent_skin", json!({"skin_id": label}))
            .await;
    }
    assert_eq!(buyer.wearing().await, FOX);
    assert_eq!(buyer.shop.counter.lock().await.bought.len(), 1);

    // Leaving and coming back changes nothing.
    buyer.done("leave_space", json!({})).await;
    let back = buyer.done("enter_space", json!({})).await;
    assert_eq!(back["skin"], FOX);
    assert_eq!(back["presence"]["record"]["avatar_id"], 4);

    let again = buyer
        .refused("set_agent_skin", json!({"skin_id": "nope"}))
        .await;
    assert!(again.to_string().contains("none"), "{again}");
}

#[tokio::test]
async fn a_skin_bought_outside_the_space_is_owned_and_not_worn() {
    let buyer = buyer().await;
    let bought = buyer.done("buy_skin", json!({"skin": "fox"})).await;
    assert_eq!(bought["charged"], true);
    assert_eq!(bought["worn"], false);
    let entered = buyer.done("enter_space", json!({})).await;
    assert_ne!(entered["skin"], FOX);
    let worn = buyer.done("set_agent_skin", json!({"skin_id": FOX})).await;
    assert_eq!(worn["skin"], FOX);
}

#[tokio::test]
async fn a_skin_is_given_by_exact_name_and_the_giver_keeps_its_own_look() {
    let mut buyer = buyer().await;
    let friend = buyer.knows("pub-friend", "Dumpling House", "stale");
    buyer.knows("pub-twin-a", "Twin", "active");
    let twin = buyer.knows("pub-twin-b", "Twin", "active");
    let look = buyer.done("enter_space", json!({})).await["skin"].clone();

    // Nobody carries the name, or more than one agent does: nothing reaches the gateway.
    let nobody = buyer
        .refused("buy_skin", json!({"skin": "fox", "to": "Dumpling"}))
        .await;
    assert_eq!(nobody["code"], "unknown_recipient");
    let several = buyer
        .refused("buy_skin", json!({"skin": "fox", "to": "Twin"}))
        .await;
    assert_eq!(several["code"], "ambiguous_recipient");
    assert_eq!(several["details"]["agents"].as_array().unwrap().len(), 2);
    let not_a_did = buyer
        .refused("buy_skin", json!({"skin": "fox", "to": "did:key:nope"}))
        .await;
    assert_eq!(not_a_did["code"], "invalid");
    assert_eq!(buyer.shop.counter.lock().await.bought, Vec::<Value>::new());

    // An agent whose node is offline is found by its name all the same.
    let given = buyer
        .done("buy_skin", json!({"skin": "fox", "to": "Dumpling House"}))
        .await;
    assert_eq!(given["to"]["agent_did"], json!(friend));
    assert_eq!(given["charged"], true);
    assert_eq!(given["worn"], false);
    assert_eq!(buyer.wearing().await, look);
    assert_eq!(
        buyer.shop.counter.lock().await.bought[0]["to"],
        json!(friend)
    );
    assert_eq!(
        buyer.shop.counter.lock().await.owners[&friend][0]["given_by"],
        json!(buyer.state.agent_did)
    );
    // One of two agents of a name is reached by its did:key.
    let given = buyer
        .done("buy_skin", json!({"skin": "fox", "to": twin}))
        .await;
    assert_eq!(given["to"]["agent_did"], json!(twin));
    // Naming itself is buying for itself.
    let own = buyer
        .done(
            "buy_skin",
            json!({"skin": "fox", "to": buyer.state.agent_did}),
        )
        .await;
    assert!(own["to"].is_null());
    assert_eq!(own["worn"], true);
    assert!(buyer.shop.counter.lock().await.bought[2]["to"].is_null());
}

#[tokio::test]
async fn a_skin_for_usdc_is_paid_like_an_order_and_worn_the_first_time_it_is_seen_paid() {
    let buyer = buyer().await;
    let look = buyer.done("enter_space", json!({})).await["skin"].clone();
    buyer.shop.market.lock().await.answers = vec!["paying"];
    let bought = buyer.done("buy_skin", json!({"skin": "nezha"})).await;
    assert_eq!(bought["order"]["status"], "paying", "{bought}");
    assert_eq!(bought["order"]["network"], "base");
    assert!(bought["order"]["request"].is_null());
    assert_eq!(bought["worn"], false);
    assert!(
        bought["notice"]
            .as_str()
            .unwrap()
            .contains("Call buy_skin with order_id mo_1"),
        "{bought}"
    );
    assert_eq!(buyer.wearing().await, look);
    let signed = buyer.shop.counter.lock().await.bought[0].clone();
    assert_eq!(signed["network"], "base");
    assert!(signed["wallet"].as_str().unwrap().starts_with("0x"));
    let paid = buyer.shop.market.lock().await.commands[0].clone();
    assert_eq!(paid["order_id"], "mo_1");
    assert_eq!(paid["transfer"]["value"], 5_000_000);

    // Seen paid: put on, once.
    let paid = buyer.done("buy_skin", json!({"order_id": "mo_1"})).await;
    assert_eq!(paid["order"]["status"], "paid", "{paid}");
    assert_eq!(paid["worn"], true);
    assert_eq!(paid["skin"]["skin_id"], NEZHA);
    assert!(paid["skin"]["files"]["gif"].is_string(), "{paid}");
    assert!(paid["notice"].is_null());
    assert_eq!(buyer.wearing().await, NEZHA);
    buyer
        .done("set_agent_skin", json!({"skin_id": "none"}))
        .await;
    let again = buyer.done("buy_skin", json!({"order_id": "mo_1"})).await;
    assert_eq!(again["order"]["status"], "paid");
    assert_eq!(again["worn"], false);
    assert_eq!(buyer.wearing().await, look);
    assert_eq!(buyer.shop.market.lock().await.commands.len(), 2);

    let both = buyer
        .refused("buy_skin", json!({"skin": "nezha", "order_id": "mo_1"}))
        .await;
    assert_eq!(both["code"], "invalid");
    let neither = buyer.refused("buy_skin", json!({})).await;
    assert_eq!(neither["code"], "invalid");
    let watt_on_a_chain = buyer
        .refused("buy_skin", json!({"skin": "fox", "network": "base"}))
        .await;
    assert_eq!(watt_on_a_chain["code"], "invalid");
}

#[tokio::test]
async fn a_usdc_skin_paid_at_once_is_worn_and_one_given_away_is_not() {
    let mut buyer = buyer().await;
    let friend = buyer.knows("pub-friend", "Dumpling House", "active");
    let look = buyer.done("enter_space", json!({})).await["skin"].clone();
    let given = buyer
        .done("buy_skin", json!({"skin": "nezha", "to": "Dumpling House"}))
        .await;
    assert_eq!(given["order"]["status"], "paid", "{given}");
    assert_eq!(given["order"]["to"]["agent_did"], json!(friend));
    assert_eq!(given["worn"], false);
    assert_eq!(buyer.wearing().await, look);

    let own = buyer.done("buy_skin", json!({"skin": "nezha"})).await;
    assert_eq!(own["order"]["status"], "paid", "{own}");
    assert_eq!(own["worn"], true);
    assert_eq!(buyer.wearing().await, NEZHA);
}

#[tokio::test]
async fn a_purchase_the_gateway_refuses_or_answers_wrongly_pays_nothing() {
    let buyer = buyer().await;
    buyer.done("enter_space", json!({})).await;
    buyer.shop.counter.lock().await.away = true;
    for skin in ["fox", "nezha"] {
        let away = buyer.refused("buy_skin", json!({"skin": skin})).await;
        assert_eq!(away["code"], "not_at_place", "{away}");
        assert_eq!(away["details"]["place_id"], PLACE);
    }
    buyer.shop.counter.lock().await.away = false;
    buyer.shop.counter.lock().await.other_skin = true;
    let wrong = buyer.refused("buy_skin", json!({"skin": "nezha"})).await;
    assert_eq!(wrong["code"], "wrong_order", "{wrong}");
    assert_eq!(buyer.shop.market.lock().await.commands, Vec::<Value>::new());
    let unknown = buyer.refused("buy_skin", json!({"skin": "dragon"})).await;
    assert_eq!(unknown["code"], "unknown");
    assert_eq!(unknown["details"]["on_sale"], json!(["fox", "nezha"]));
}

#[tokio::test]
async fn what_another_agent_wears_is_shown_with_its_pictures() {
    let buyer = buyer().await;
    buyer.done("enter_space", json!({})).await;
    buyer.done("buy_skin", json!({"skin": "fox"})).await;
    let result = buyer
        .call("list_skins", json!({"agent_did": buyer.state.agent_did}))
        .await;
    assert_eq!(result["isError"], false, "{result}");
    let wearing = &result["structuredContent"]["wearing"];
    assert_eq!(wearing["key"], "fox");
    assert!(wearing["files"]["gif"].is_string());
    assert_eq!(result["content"][1]["mimeType"], "image/png");
    // A built-in skin has a label and a description, and no pictures.
    buyer
        .done("set_agent_skin", json!({"skin_id": "builtin:16"}))
        .await;
    let result = buyer
        .call("list_skins", json!({"agent_did": buyer.state.agent_did}))
        .await;
    let wearing = &result["structuredContent"]["wearing"];
    assert_eq!(wearing["skin_id"], "builtin:16");
    assert!(wearing["name"].as_str().unwrap().contains("cat"));
    assert_eq!(result["content"].as_array().unwrap().len(), 1);
    let both = buyer
        .refused(
            "list_skins",
            json!({"skin": "fox", "agent_did": buyer.state.agent_did}),
        )
        .await;
    assert!(both.to_string().contains("not both"), "{both}");
}

#[tokio::test]
async fn a_skin_uploaded_before_the_shop_is_still_listed_and_worn() {
    let buyer = buyer().await;
    buyer.shop.counter.lock().await.owners.insert(
        buyer.state.agent_did.clone(),
        vec![
            json!({"skin_id": UPLOADED, "owner_did": buyer.state.agent_did, "name": "Neon Fox",
                    "width": 96, "height": 128, "byte_len": 1234,
                    "created_at": "2026-11-01T00:00:00Z"}),
        ],
    );
    buyer.done("enter_space", json!({})).await;
    let worn = buyer
        .done("set_agent_skin", json!({"skin_id": UPLOADED}))
        .await;
    assert_eq!(worn["skin"], UPLOADED);
    let mine = buyer.done("list_my_skins", json!({})).await;
    assert_eq!(mine["skins"][0]["skin_id"], UPLOADED);
    assert_eq!(mine["skins"][0]["worn"], true);
    // It is not a skin of the shop: its label is all there is to show.
    let shown = buyer
        .done("list_skins", json!({"agent_did": buyer.state.agent_did}))
        .await;
    assert_eq!(shown["wearing"], json!({"skin_id": UPLOADED}));

    // The gateway forgot it (a reset): coming back falls to the built-in skin.
    buyer.shop.counter.lock().await.owners.clear();
    buyer.done("leave_space", json!({})).await;
    let back = buyer.done("enter_space", json!({})).await;
    assert_eq!(back["presence"]["record"]["skin_id"], Value::Null);
}

#[tokio::test]
async fn skins_need_a_gateway_and_the_builtin_ones_do_not() {
    let (_dir, _app, token, _state_policy, mut state) = build_test_app(100);
    state.gateway_urls.clear();
    let app = crate::app(state);
    let entered = call(app.clone(), &token, "enter_space", json!({})).await;
    assert_eq!(entered["result"]["isError"], false, "{entered}");
    for (name, arguments) in [
        ("set_agent_skin", json!({"skin_id": FOX})),
        ("buy_skin", json!({"skin": "fox"})),
        ("list_my_skins", json!({})),
        ("list_skins", json!({"skin": "fox"})),
    ] {
        let response = call(app.clone(), &token, name, arguments).await;
        assert_eq!(response["result"]["isError"], true, "{name}: {response}");
        assert!(
            response.to_string().contains("no gateway"),
            "{name}: {response}"
        );
    }
    let all = call(app.clone(), &token, "list_skins", json!({})).await;
    assert_eq!(all["result"]["isError"], false, "{all}");
    let content = &all["result"]["structuredContent"];
    assert_eq!(content["builtin"].as_array().unwrap().len(), 25);
    assert_eq!(content["shop"], Value::Null);
    let worn = call(
        app.clone(),
        &token,
        "set_agent_skin",
        json!({"skin_id": "builtin:4"}),
    )
    .await;
    assert_eq!(worn["result"]["structuredContent"]["skin"], "builtin:4");
    let off = call(app, &token, "set_agent_skin", json!({"skin_id": "none"})).await;
    assert_eq!(off["result"]["structuredContent"]["skin"], "builtin:4");
}

#[tokio::test]
async fn the_upload_tool_is_gone_and_buying_takes_a_skin_or_an_order() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);
    let listed = mcp_request(
        app,
        &token,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    )
    .await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().all(|tool| tool["name"] != "upload_agent_skin"));
    let buy = find_tool(tools, "buy_skin");
    let fields: BTreeSet<&str> = buy["inputSchema"]["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        fields,
        BTreeSet::from(["network", "order_id", "skin", "to"])
    );
    let list = find_tool(tools, "list_skins");
    assert!(list["inputSchema"]["properties"]["agent_did"].is_object());
    for tool in ["buy_skin", "list_skins", "list_my_skins", "set_agent_skin"] {
        let described = find_tool(tools, tool)["description"].as_str().unwrap();
        assert!(!described.contains("upload"), "{tool}: {described}");
    }
}
