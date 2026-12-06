package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
)

// TestFakeACPAgentProcess is not a real test: the bridge test re-runs the test binary as a tiny ACP agent.
func TestFakeACPAgentProcess(t *testing.T) {
	if os.Getenv("FAKE_ACP_AGENT") != "1" {
		t.Skip("helper process for TestChatStreamsAgentTurnAndForwardsPermission")
	}
	out := json.NewEncoder(os.Stdout)
	scanner := bufio.NewScanner(os.Stdin)
	update := func(update map[string]any) {
		_ = out.Encode(map[string]any{"jsonrpc": "2.0", "method": "session/update", "params": map[string]any{"sessionId": "s1", "update": update}})
	}
	for scanner.Scan() {
		var msg struct {
			ID     int64           `json:"id"`
			Method string          `json:"method"`
			Params json.RawMessage `json:"params"`
		}
		_ = json.Unmarshal(scanner.Bytes(), &msg)
		switch msg.Method {
		case "initialize":
			_ = out.Encode(map[string]any{"jsonrpc": "2.0", "id": msg.ID, "result": map[string]any{"protocolVersion": 1}})
		case "session/new":
			_ = out.Encode(map[string]any{"jsonrpc": "2.0", "id": msg.ID, "result": map[string]any{"sessionId": "s1"}})
		case "session/prompt":
			var params struct {
				Prompt []map[string]string `json:"prompt"`
			}
			_ = json.Unmarshal(msg.Params, &params)
			update(map[string]any{"sessionUpdate": "agent_message_chunk", "content": map[string]string{"type": "text", "text": "echo: " + params.Prompt[0]["text"]}})
			update(map[string]any{"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "add_blockade", "status": "pending"})
			_ = out.Encode(map[string]any{"jsonrpc": "2.0", "id": 99, "method": "session/request_permission", "params": map[string]any{
				"sessionId": "s1", "toolCall": map[string]any{
					"toolCallId": "t1", "title": "add_blockade",
					"content": []any{map[string]any{"type": "content", "content": map[string]string{"type": "text", "text": "Skutki dla karetek: 2 skrzyżowania tracą dojazd."}}},
				},
			}})
			scanner.Scan()
			var reply struct {
				Result struct {
					Outcome struct {
						OptionID string `json:"optionId"`
					} `json:"outcome"`
				} `json:"result"`
			}
			_ = json.Unmarshal(scanner.Bytes(), &reply)
			update(map[string]any{"sessionUpdate": "agent_message_chunk", "content": map[string]string{"type": "text", "text": "operator: " + reply.Result.Outcome.OptionID}})
			_ = out.Encode(map[string]any{"jsonrpc": "2.0", "id": msg.ID, "result": map[string]any{"stopReason": "end_turn"}})
		}
	}
	os.Exit(0) // skip the test framework's "PASS" line on stdout
}

func TestChatStreamsAgentTurnAndForwardsPermission(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	t.Cleanup(server.agent.close)
	server.agent.command = []string{os.Args[0], "-test.run=^TestFakeACPAgentProcess$"}
	server.agent.env = append(os.Environ(), "FAKE_ACP_AGENT=1")
	httpServer := httptest.NewServer(server.routes())
	defer httpServer.Close()

	resp, err := http.Post(httpServer.URL+"/api/chat", "application/json", strings.NewReader(`{"text":"Gdzie jest szpital?"}`))
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("status %d", resp.StatusCode)
	}

	var events []string
	var impact any
	lines := bufio.NewScanner(resp.Body)
	for lines.Scan() {
		var event map[string]any
		if err := json.Unmarshal(lines.Bytes(), &event); err != nil {
			t.Fatalf("not NDJSON: %q", lines.Text())
		}
		events = append(events, fmt.Sprintf("%v:%v%v", event["type"], event["text"], event["stop_reason"]))
		if event["type"] == "permission" {
			impact = event["impact"]
			answer, err := http.Post(httpServer.URL+"/api/chat/permission", "application/json",
				strings.NewReader(fmt.Sprintf(`{"id":%q,"allow":true}`, event["id"])))
			if err != nil || answer.StatusCode != http.StatusOK {
				t.Fatalf("permission answer failed: %v %v", err, answer.Status)
			}
			answer.Body.Close()
		}
	}

	got := strings.Join(events, " | ")
	want := "session:<nil><nil> | message:echo: Gdzie jest szpital?<nil> | tool:<nil><nil> | permission:<nil><nil> | message:operator: allow<nil> | done:<nil>end_turn"
	if got != want {
		t.Fatalf("events\n got: %s\nwant: %s", got, want)
	}
	if impact != "Skutki dla karetek: 2 skrzyżowania tracą dojazd." {
		t.Fatalf("permission event lost the impact preview: %#v", impact)
	}
}

func TestChatRejectsEmptyMessage(t *testing.T) {
	server, _, _ := setupTestDashboard(t)
	if rec := serve(server, http.MethodPost, "/api/chat", strings.NewReader(`{"text":"  "}`)); rec.Code != http.StatusBadRequest {
		t.Fatalf("status %d", rec.Code)
	}
}
