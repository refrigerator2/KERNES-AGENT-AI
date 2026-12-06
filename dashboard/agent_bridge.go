package main

import (
	"bufio"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

// The dashboard talks to agent/acp_agent.py exactly like JetBrains Air does: ACP JSON-RPC over the agent's stdio.

const (
	maxChatBodyBytes      = 32 * 1024 * 1024 // base64 photo (10 MiB) or voice clip (15 MiB)
	agentPermissionWindow = 5 * time.Minute
)

var errAgentExited = errors.New("agent process exited")

type rpcMessage struct {
	ID     json.RawMessage `json:"id,omitempty"`
	Method string          `json:"method,omitempty"`
	Params json.RawMessage `json:"params,omitempty"`
	Result json.RawMessage `json:"result,omitempty"`
	Error  *struct {
		Message string `json:"message"`
	} `json:"error,omitempty"`
}

type agentEvent map[string]any

type agentProcess struct {
	cmd         *exec.Cmd
	stdin       io.WriteCloser
	writeMu     sync.Mutex
	stdinClosed bool
	done        chan struct{}
}

func (p *agentProcess) send(frame any) error {
	line, err := json.Marshal(frame)
	if err != nil {
		return err
	}
	p.writeMu.Lock()
	defer p.writeMu.Unlock()
	if p.stdinClosed {
		return errAgentExited
	}
	_, err = p.stdin.Write(append(line, '\n'))
	return err
}

func (p *agentProcess) closeStdin() {
	p.writeMu.Lock()
	defer p.writeMu.Unlock()
	if !p.stdinClosed {
		p.stdinClosed = true
		_ = p.stdin.Close()
	}
}

type chatListener struct {
	events chan agentEvent
	stop   chan struct{}
}

type agentBridge struct {
	command []string
	dir     string
	env     []string

	startMu sync.Mutex // serializes process start + ACP initialize

	mu          sync.Mutex
	proc        *agentProcess
	nextID      int64
	pending     map[int64]chan rpcMessage
	sessions    map[string]bool
	listeners   map[string]*chatListener
	permissions map[string]chan bool
}

func newAgentBridge(config ServerConfig) *agentBridge {
	return &agentBridge{
		command: []string{config.AgentPython, config.AgentScript},
		dir:     filepath.Dir(config.AgentScript),
		env: append(os.Environ(),
			"CRISIS_DB_PATH="+config.DatabasePath,
			"CRISIS_ENGINE_PATH="+config.EngineBinaryPath,
			"CRISIS_GRAPH_PATH="+config.GraphPath,
			"WARSAW_GRAPH_PATH="+config.GraphPath,
			"OLLAMA_HOST="+config.OllamaHost,
			"OLLAMA_MODEL="+config.OllamaModel,
		),
		pending:     map[int64]chan rpcMessage{},
		sessions:    map[string]bool{},
		listeners:   map[string]*chatListener{},
		permissions: map[string]chan bool{},
	}
}

func (b *agentBridge) ensureStarted(ctx context.Context) (*agentProcess, error) {
	b.startMu.Lock()
	defer b.startMu.Unlock()
	b.mu.Lock()
	if b.proc != nil {
		select {
		case <-b.proc.done:
		default:
			proc := b.proc
			b.mu.Unlock()
			return proc, nil
		}
	}
	b.sessions = map[string]bool{} // sessions die with the old process
	b.mu.Unlock()

	cmd := exec.Command(b.command[0], b.command[1:]...)
	cmd.Dir, cmd.Env, cmd.Stderr = b.dir, b.env, os.Stderr
	stdin, err := cmd.StdinPipe()
	if err != nil {
		return nil, err
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return nil, err
	}
	if err := cmd.Start(); err != nil {
		_ = stdin.Close()
		return nil, fmt.Errorf("start agent %s: %w", b.command[len(b.command)-1], err)
	}
	proc := &agentProcess{cmd: cmd, stdin: stdin, done: make(chan struct{})}
	go func() {
		b.readLoop(proc, stdout)
		proc.closeStdin()
		_ = cmd.Process.Kill()
		_ = cmd.Wait()
		close(proc.done)
	}()

	initCtx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	if _, err := b.call(initCtx, proc, "initialize", map[string]any{
		"protocolVersion":    1,
		"clientCapabilities": map[string]any{"fs": map[string]bool{"readTextFile": false, "writeTextFile": false}},
		"clientInfo":         map[string]string{"name": "nawigator-dashboard", "version": "0.1.0"},
	}); err != nil {
		proc.closeStdin()
		_ = cmd.Process.Kill()
		return nil, fmt.Errorf("initialize agent: %w", err)
	}
	b.mu.Lock()
	b.proc = proc
	b.mu.Unlock()
	log.Printf("[dashboard] agent started (pid %d)", cmd.Process.Pid)
	return proc, nil
}

func (b *agentBridge) close() {
	b.mu.Lock()
	proc := b.proc
	b.proc = nil
	b.mu.Unlock()
	if proc != nil {
		proc.closeStdin()
		_ = proc.cmd.Process.Kill()
		<-proc.done
	}
}

func (b *agentBridge) call(ctx context.Context, proc *agentProcess, method string, params any) (json.RawMessage, error) {
	b.mu.Lock()
	b.nextID++
	id := b.nextID
	reply := make(chan rpcMessage, 1)
	b.pending[id] = reply
	b.mu.Unlock()
	defer func() {
		b.mu.Lock()
		delete(b.pending, id)
		b.mu.Unlock()
	}()

	if err := proc.send(map[string]any{"jsonrpc": "2.0", "id": id, "method": method, "params": params}); err != nil {
		return nil, fmt.Errorf("send %s: %w", method, err)
	}
	select {
	case msg := <-reply:
		if msg.Error != nil {
			return nil, fmt.Errorf("agent %s: %s", method, msg.Error.Message)
		}
		return msg.Result, nil
	case <-proc.done:
		return nil, errAgentExited
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

func (b *agentBridge) readLoop(proc *agentProcess, stdout io.Reader) {
	scanner := bufio.NewScanner(stdout)
	scanner.Buffer(make([]byte, 64*1024), 16*1024*1024)
	for scanner.Scan() {
		var msg rpcMessage
		if err := json.Unmarshal(scanner.Bytes(), &msg); err != nil {
			log.Printf("[dashboard] agent sent a non-JSON line: %v", err)
			continue
		}
		switch {
		case msg.Method == "":
			var id int64
			if json.Unmarshal(msg.ID, &id) == nil {
				b.mu.Lock()
				reply := b.pending[id]
				delete(b.pending, id) // remove under lock so a duplicate reply cannot block readLoop
				b.mu.Unlock()
				if reply != nil {
					reply <- msg
				}
			}
		case msg.Method == "session/update":
			b.handleUpdate(msg.Params)
		case msg.Method == "session/request_permission":
			go b.handlePermission(proc, msg)
		case len(msg.ID) > 0:
			_ = proc.send(map[string]any{
				"jsonrpc": "2.0", "id": msg.ID,
				"error": map[string]any{"code": -32601, "message": "method not supported by dashboard"},
			})
		}
	}
	if err := scanner.Err(); err != nil {
		log.Printf("[dashboard] agent stdout closed: %v", err)
	}
}

func (b *agentBridge) emit(sessionID string, event agentEvent) {
	b.mu.Lock()
	listener := b.listeners[sessionID]
	b.mu.Unlock()
	if listener == nil {
		return
	}
	select {
	case listener.events <- event:
	default:
		log.Printf("[dashboard] chat event dropped for session %s", sessionID)
	}
}

func (b *agentBridge) handleUpdate(params json.RawMessage) {
	var payload struct {
		SessionID string `json:"sessionId"`
		Update    struct {
			Kind    string `json:"sessionUpdate"`
			Content struct {
				Type string `json:"type"`
				Text string `json:"text"`
			} `json:"content"`
			ToolCallID string `json:"toolCallId"`
			Title      string `json:"title"`
			Status     string `json:"status"`
			RawOutput  any    `json:"rawOutput"`
		} `json:"update"`
	}
	if json.Unmarshal(params, &payload) != nil {
		return
	}
	update := payload.Update
	switch update.Kind {
	case "agent_message_chunk":
		if update.Content.Type == "text" {
			b.emit(payload.SessionID, agentEvent{"type": "message", "text": update.Content.Text})
		}
	case "tool_call":
		b.emit(payload.SessionID, agentEvent{"type": "tool", "id": update.ToolCallID, "title": update.Title, "status": update.Status})
	case "tool_call_update":
		b.emit(payload.SessionID, agentEvent{"type": "tool", "id": update.ToolCallID, "status": update.Status, "output": update.RawOutput})
	}
}

// handlePermission forwards the agent's human-in-the-loop gate to the browser and waits for the operator.
func (b *agentBridge) handlePermission(proc *agentProcess, msg rpcMessage) {
	var request struct {
		SessionID string `json:"sessionId"`
		ToolCall struct {
			ToolCallID string `json:"toolCallId"`
			Title      string `json:"title"`
			RawInput   any    `json:"rawInput"`
			Content    []struct {
				Content struct {
					Type string `json:"type"`
					Text string `json:"text"`
				} `json:"content"`
			} `json:"content"`
		} `json:"toolCall"`
	}
	_ = json.Unmarshal(msg.Params, &request)
	// The agent puts the ambulance impact preview here; the operator must see it next to Approve/Reject.
	var impact []string
	for _, item := range request.ToolCall.Content {
		if item.Content.Type == "text" && strings.TrimSpace(item.Content.Text) != "" {
			impact = append(impact, strings.TrimSpace(item.Content.Text))
		}
	}

	token := randomToken()
	answer := make(chan bool, 1)
	b.mu.Lock()
	listener := b.listeners[request.SessionID]
	if listener != nil {
		b.permissions[token] = answer
	}
	b.mu.Unlock()

	allowed := false
	if listener != nil {
		event := agentEvent{
			"type": "permission", "id": token, "tool_id": request.ToolCall.ToolCallID, "title": request.ToolCall.Title,
		}
		if len(impact) > 0 {
			event["impact"] = strings.Join(impact, "\n")
		}
		if request.ToolCall.RawInput != nil {
			event["args"] = request.ToolCall.RawInput
		}
		// Deliver permission prompts with a blocking select so a full stream buffer never hides an approval dialog.
		delivered := false
		select {
		case listener.events <- event:
			delivered = true
		case <-listener.stop:
		case <-proc.done:
		case <-time.After(agentPermissionWindow):
		}
		if delivered {
			select {
			case allowed = <-answer:
			case <-listener.stop:
			case <-proc.done:
			case <-time.After(agentPermissionWindow):
			}
		}
		b.mu.Lock()
		delete(b.permissions, token)
		b.mu.Unlock()
	}
	optionID := "deny"
	if allowed {
		optionID = "allow"
	}
	_ = proc.send(map[string]any{
		"jsonrpc": "2.0", "id": msg.ID,
		"result": map[string]any{"outcome": map[string]string{"outcome": "selected", "optionId": optionID}},
	})
}

func (b *agentBridge) answerPermission(token string, allow bool) bool {
	b.mu.Lock()
	answer := b.permissions[token]
	delete(b.permissions, token)
	b.mu.Unlock()
	if answer == nil {
		return false
	}
	answer <- allow
	return true
}

func (b *agentBridge) session(ctx context.Context, proc *agentProcess, requested string) (string, error) {
	b.mu.Lock()
	known := b.sessions[requested]
	b.mu.Unlock()
	if known {
		return requested, nil
	}
	raw, err := b.call(ctx, proc, "session/new", map[string]any{"cwd": filepath.Dir(b.dir), "mcpServers": []any{}})
	if err != nil {
		return "", err
	}
	var created struct {
		SessionID string `json:"sessionId"`
	}
	if err := json.Unmarshal(raw, &created); err != nil || created.SessionID == "" {
		return "", fmt.Errorf("agent returned no session id")
	}
	b.mu.Lock()
	b.sessions[created.SessionID] = true
	b.mu.Unlock()
	return created.SessionID, nil
}

func (b *agentBridge) listen(sessionID string) (*chatListener, bool) {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.listeners[sessionID] != nil {
		return nil, false
	}
	listener := &chatListener{events: make(chan agentEvent, 256), stop: make(chan struct{})}
	b.listeners[sessionID] = listener
	return listener, true
}

func (b *agentBridge) unlisten(sessionID string, listener *chatListener) {
	b.mu.Lock()
	if b.listeners[sessionID] == listener {
		delete(b.listeners, sessionID)
	}
	b.mu.Unlock()
	close(listener.stop)
}

func randomToken() string {
	buf := make([]byte, 16)
	_, _ = rand.Read(buf)
	return hex.EncodeToString(buf)
}

type chatAttachment struct {
	MimeType string `json:"mime_type"`
	Data     string `json:"data"` // base64, passed to the agent untouched; the agent validates size and format
}

// handleChat runs one agent turn and streams its events to the browser as NDJSON.
func (server *DashboardServer) handleChat(writer http.ResponseWriter, request *http.Request) {
	request.Body = http.MaxBytesReader(writer, request.Body, maxChatBodyBytes)
	var payload struct {
		SessionID string          `json:"session_id"`
		Text      string          `json:"text"`
		Image     *chatAttachment `json:"image"`
		Audio     *chatAttachment `json:"audio"`
	}
	if err := json.NewDecoder(request.Body).Decode(&payload); err != nil {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "invalid JSON body"})
		return
	}
	var blocks []map[string]string
	if text := strings.TrimSpace(payload.Text); text != "" {
		blocks = append(blocks, map[string]string{"type": "text", "text": text})
	}
	for kind, attachment := range map[string]*chatAttachment{"image": payload.Image, "audio": payload.Audio} {
		if attachment != nil && attachment.Data != "" {
			// Browsers send "audio/webm;codecs=opus"; the agent matches the bare MIME type.
			mimeType := strings.TrimSpace(strings.SplitN(attachment.MimeType, ";", 2)[0])
			blocks = append(blocks, map[string]string{"type": kind, "mimeType": mimeType, "data": attachment.Data})
		}
	}
	if len(blocks) == 0 {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "text, image or audio is required"})
		return
	}

	ctx := request.Context()
	proc, err := server.agent.ensureStarted(ctx)
	if err != nil {
		log.Printf("[dashboard] agent unavailable: %v", err)
		writeJSON(writer, http.StatusServiceUnavailable, map[string]string{"error": "Asystent AI jest niedostępny: " + err.Error()})
		return
	}
	sessionID, err := server.agent.session(ctx, proc, payload.SessionID)
	if err != nil {
		writeJSON(writer, http.StatusServiceUnavailable, map[string]string{"error": "Asystent AI jest niedostępny: " + err.Error()})
		return
	}
	listener, ok := server.agent.listen(sessionID)
	if !ok {
		writeJSON(writer, http.StatusConflict, map[string]string{"error": "Asystent jeszcze odpowiada na poprzednią wiadomość."})
		return
	}
	defer server.agent.unlisten(sessionID, listener)

	writer.Header().Set("Content-Type", "application/x-ndjson; charset=utf-8")
	writer.Header().Set("Cache-Control", "no-cache")
	writer.WriteHeader(http.StatusOK)
	flusher, _ := writer.(http.Flusher)
	encoder := json.NewEncoder(writer)
	send := func(event agentEvent) {
		_ = encoder.Encode(event)
		if flusher != nil {
			flusher.Flush()
		}
	}
	send(agentEvent{"type": "session", "session_id": sessionID})

	type promptResult struct {
		raw json.RawMessage
		err error
	}
	done := make(chan promptResult, 1)
	go func() {
		raw, err := server.agent.call(ctx, proc, "session/prompt", map[string]any{"sessionId": sessionID, "prompt": blocks})
		done <- promptResult{raw, err}
	}()

	for {
		select {
		case event := <-listener.events:
			send(event)
		case result := <-done:
			// Updates are read before the prompt reply, but select may pick the reply first: flush what is queued.
			for drained := false; !drained; {
				select {
				case event := <-listener.events:
					send(event)
				default:
					drained = true
				}
			}
			if result.err != nil {
				send(agentEvent{"type": "error", "error": result.err.Error()})
				return
			}
			var response struct {
				StopReason string `json:"stopReason"`
			}
			_ = json.Unmarshal(result.raw, &response)
			send(agentEvent{"type": "done", "stop_reason": response.StopReason})
			return
		case <-ctx.Done():
			_ = proc.send(map[string]any{"jsonrpc": "2.0", "method": "session/cancel", "params": map[string]string{"sessionId": sessionID}})
			return
		}
	}
}

func (server *DashboardServer) handleChatPermission(writer http.ResponseWriter, request *http.Request) {
	request.Body = http.MaxBytesReader(writer, request.Body, maxReportBodyBytes)
	var payload struct {
		ID    string `json:"id"`
		Allow bool   `json:"allow"`
	}
	if err := json.NewDecoder(request.Body).Decode(&payload); err != nil {
		writeJSON(writer, http.StatusBadRequest, map[string]string{"error": "invalid JSON body"})
		return
	}
	if !server.agent.answerPermission(payload.ID, payload.Allow) {
		writeJSON(writer, http.StatusNotFound, map[string]string{"error": "Ta prośba o zgodę już wygasła."})
		return
	}
	writeJSON(writer, http.StatusOK, map[string]bool{"ok": true})
}
