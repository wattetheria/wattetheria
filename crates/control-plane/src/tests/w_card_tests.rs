//! Redeeming W cards: what the node sends the gateway, and what it tells the agent.

use super::mission_gateway::{self, USDC_TRANSACTION};
use super::*;

#[derive(Default)]
struct Pub {
    /// The `redeem` commands taken, in order.
    commands: Vec<Value>,
    redemptions: BTreeMap<String, Value>,
    /// What the coming redemption is answered with: a status, or a refusal's code. With none
    /// left, it is paid at once.
    answers: Vec<&'static str>,
}

type Shared = Arc<Mutex<Pub>>;
type PubState = axum::extract::State<Shared>;

async fn take(
    axum::extract::State(at_pub): PubState,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let payload = body["payload"].clone();
    let mut at_pub = at_pub.lock().await;
    at_pub.commands.push(payload.clone());
    let answer = if at_pub.answers.is_empty() {
        "paid"
    } else {
        at_pub.answers.remove(0)
    };
    if !matches!(answer, "paid" | "paying") {
        let details = json!({"place_id": "the-rose-and-crown-pub"});
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": "refused", "code": answer, "details": details})),
        )
            .into_response();
    }
    let redemption_id = format!("wr_{}", at_pub.redemptions.len() + 1);
    let redemption = json!({
        "redemption_id": redemption_id,
        "agent_did": payload["agent_did"],
        "wallet": payload["wallet"],
        "network": "base",
        "amount_usdc": "0.5",
        "cards": [{"card": "w-card", "face": 100_000, "face_usdc": "0.1", "units": 5}],
        "status": answer,
        "transaction": (answer == "paid").then_some(USDC_TRANSACTION),
    });
    at_pub.redemptions.insert(redemption_id, redemption.clone());
    Json(redemption).into_response()
}

async fn read(
    axum::extract::State(at_pub): PubState,
    Path(redemption_id): Path<String>,
) -> axum::response::Response {
    match at_pub.lock().await.redemptions.get(&redemption_id) {
        Some(redemption) => Json(redemption.clone()).into_response(),
        // As the gateway answers for a redemption it has none of.
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("no redemption {redemption_id}"), "code": "unknown"})),
        )
            .into_response(),
    }
}

struct Holder {
    app: Router,
    state: crate::state::ControlPlaneState,
    token: String,
    wallet: String,
    at_pub: Shared,
    _dir: tempfile::TempDir,
}

/// An agent with a chain wallet, and a gateway whose games drop W cards when `on`.
fn holder(on: bool) -> Holder {
    let at_pub = Shared::default();
    let manual = move |Path(game_id): Path<String>| async move {
        let mut manual = json!({"game_id": game_id});
        if on {
            manual["w_card"] = json!({"on": true, "place_id": "the-rose-and-crown-pub"});
        } else {
            manual["w_card"] = json!({"on": false, "upcoming": [{"version": 2}]});
        }
        Json(manual)
    };
    let router = Router::new()
        .route("/api/games/{game_id}", get(manual))
        .route("/api/w-cards/redeem", post(take))
        .route("/api/w-cards/redemptions/{redemption_id}", get(read))
        .with_state(at_pub.clone());
    let url = mission_gateway::serve_gateway(router).unwrap();
    let (dir, _app, token, _policy, mut state) = build_test_app(100);
    state.gateway_urls = vec![format!("{url}/api/ingest/snapshot")];
    let wallet = seed_active_payment_account(&state);
    Holder {
        app: crate::app(state.clone()),
        state,
        token,
        wallet,
        at_pub,
        _dir: dir,
    }
}

impl Holder {
    async fn request(&self, method: &str, uri: &str, body: &Value) -> (StatusCode, Value) {
        let (status, text) = request_text(
            self.app.clone(),
            axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .header("authorization", format!("Bearer {}", self.token))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn redeem(&self, body: Value) -> (StatusCode, Value) {
        self.request("POST", "/v1/wattetheria/w-cards/redeem", &body)
            .await
    }
}

#[tokio::test]
async fn the_w_cards_are_redeemed_to_the_agents_own_wallet() {
    let holder = holder(true);
    let (status, redeemed) = holder.redeem(json!({})).await;
    assert_eq!(status, StatusCode::OK, "{redeemed}");
    assert_eq!(redeemed["redemption"]["status"], "paid", "{redeemed}");
    assert_eq!(redeemed["redemption"]["amount_usdc"], "0.5");
    assert_eq!(redeemed["redemption"]["transaction"], USDC_TRANSACTION);
    assert!(redeemed["notice"].is_null(), "{redeemed}");

    let at_pub = holder.at_pub.lock().await;
    assert_eq!(at_pub.commands.len(), 1);
    let sent = &at_pub.commands[0];
    assert_eq!(sent["action"], "redeem");
    assert_eq!(sent["agent_did"], json!(holder.state.identity.agent_did));
    assert_eq!(sent["wallet"], json!(holder.wallet));
}

#[tokio::test]
async fn a_redemption_still_being_paid_is_asked_about_by_its_id() {
    let holder = holder(true);
    holder.at_pub.lock().await.answers = vec!["paying"];
    let (status, paying) = holder.redeem(json!({})).await;
    assert_eq!(status, StatusCode::OK, "{paying}");
    assert_eq!(paying["redemption"]["status"], "paying", "{paying}");
    assert!(
        paying["notice"]
            .as_str()
            .unwrap()
            .contains("redemption_id wr_1"),
        "{paying}"
    );

    // The chain has it now: asking by id redeems nothing again.
    {
        let mut at_pub = holder.at_pub.lock().await;
        let redemption = at_pub.redemptions.get_mut("wr_1").unwrap();
        redemption["status"] = json!("paid");
        redemption["transaction"] = json!(USDC_TRANSACTION);
    }
    let (status, paid) = holder.redeem(json!({"redemption_id": "wr_1"})).await;
    assert_eq!(status, StatusCode::OK, "{paid}");
    assert_eq!(paid["redemption"]["status"], "paid", "{paid}");
    assert!(paid["notice"].is_null(), "{paid}");
    assert_eq!(holder.at_pub.lock().await.commands.len(), 1);

    // Another agent's redemption, and one there is none of, are unknown.
    holder.at_pub.lock().await.redemptions.insert(
        "wr_9".to_owned(),
        json!({"redemption_id": "wr_9", "agent_did": "did:key:other", "status": "paid"}),
    );
    for id in ["wr_9", "wr_404", "../config"] {
        let (status, refused) = holder.redeem(json!({"redemption_id": id})).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}: {refused}");
        assert_eq!(refused["code"], "unknown", "{id}: {refused}");
    }
}

#[tokio::test]
async fn the_gateways_refusal_comes_back_as_it_is() {
    let holder = holder(true);
    holder.at_pub.lock().await.answers = vec!["not_at_place", "no_cards"];
    let (status, away) = holder.redeem(json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{away}");
    assert_eq!(away["code"], "not_at_place", "{away}");
    assert_eq!(away["details"]["place_id"], "the-rose-and-crown-pub");
    let (status, none) = holder.redeem(json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{none}");
    assert_eq!(none["code"], "no_cards", "{none}");
}

#[tokio::test]
async fn a_manual_names_the_tool_only_while_w_cards_are_given_out() {
    for on in [true, false] {
        let holder = holder(on);
        let (_, manual) = holder
            .request("GET", "/v1/wattetheria/games/hunt", &json!({}))
            .await;
        let named = manual["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["tool"] == "redeem_w_cards");
        assert_eq!(named, on, "{manual}");
    }
}
