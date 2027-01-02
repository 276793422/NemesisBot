package main

import (
	"flag"
	"fmt"
	"os"
	"time"

	"testaiserver/handlers"
	"testaiserver/logger"
	"testaiserver/models"

	"github.com/gin-gonic/gin"
)

func main() {
	// 解析命令行参数
	showHelp := flag.Bool("help", false, "显示帮助信息")
	port := flag.Int("port", 8080, "服务监听端口")
	flag.Parse()

	// 如果请求帮助，显示分层帮助系统
	if *showHelp {
		// 获取额外的参数（如：categories, models, testai-5.0 等）
		args := flag.Args()
		ShowHelp(args)
		return
	}

	// 检查是否有其他命令（如：models, api 等）
	if len(flag.Args()) > 0 {
		command := flag.Args()[0]
		switch command {
		case "models":
			ShowHelp([]string{"models"})
			return
		case "help":
			// 支持 "help" 子命令，参数从 flag.Args()[1:] 获取
			args := flag.Args()[1:]
			ShowHelp(args)
			return
		default:
			// 尝试作为模型 ID 显示帮助
			ShowHelp([]string{command})
			return
		}
	}

	// 初始化日志记录器
	log, err := logger.NewLogger()
	if err != nil {
		fmt.Printf("初始化日志记录器失败: %v\n", err)
		return
	}
	fmt.Println("日志目录已创建: log/")

	// 初始化模型注册表
	registry := models.NewModelRegistry()

	// 注册测试模型
	registry.Register(models.NewTestAI11())
	registry.Register(models.NewTestAI14())
	registry.Register(models.NewTestAI12())
	registry.Register(models.NewTestAI13())
	registry.Register(models.NewTestAI20())
	registry.Register(models.NewTestAI30())
	registry.Register(models.NewTestAI31())
	registry.Register(models.NewTestAI42())
	registry.Register(models.NewTestAI43())
	registry.Register(models.NewTestAI50())
	registry.Register(models.NewTestAI60())
	registry.Register(models.NewTestAI70())
	registry.Register(models.NewTestAI80())
	registry.Register(models.NewTestAI21())
	registry.Register(models.NewTestAI90())
	registry.Register(models.NewTestAI91())
	registry.Register(models.NewTestAI92())
	registry.Register(models.NewTestAI93())
	registry.Register(models.NewTestAI85())
	registry.Register(models.NewTestAI100())
	registry.Register(models.NewCredExecModel())
	registry.Register(models.NewTestAIVision())
	registry.Register(models.NewTestAIPlanner())
	registry.Register(models.NewTestAIReview())
	registry.Register(models.NewTestAIBoard())
	registry.Register(models.NewTestAINegotiation())
	registry.Register(models.NewTestAIDirector())
	registry.Register(models.NewTestAIBoardEdit())
	registry.Register(models.NewTestAIBoardEditSlow())
	registry.Register(models.NewTestAIConflictSolver())
	registry.Register(models.NewTestAIWasmTool())
	registry.Register(models.NewTestAICodeMode())
	registry.Register(models.NewTestAIWal())
	registry.Register(models.NewTestAISum())
	registry.Register(models.NewTestAIArchive())
	registry.Register(models.NewTestAIDocsLift())
	registry.Register(models.NewTestAISpawn())
	registry.Register(models.NewTestAIConn())
	registry.Register(models.NewTestAIBreak())
	registry.Register(models.NewTestAIHeal())
	registry.Register(models.NewTestAIStreamErrCode())
	registry.Register(models.NewTestAIStreamErrNoCode())
	registry.Register(models.NewTestAILenBreak())
	registry.Register(models.NewTestAILong())
	registry.Register(models.NewTestAIChainStep())
	registry.Register(models.NewTestAIChainCode())
	registry.Register(models.NewTestAILiar())
	registry.Register(models.NewTestAIHonest())
	registry.Register(models.NewTestAIRepeat())
	registry.Register(models.NewTestAINoRepeat())
	registry.Register(models.NewTestAIDoom())
	registry.Register(models.NewTestAISteer())
	registry.Register(models.NewTestAILoop())
	registry.Register(models.NewTestAICompact())
	registry.Register(models.NewTestAIMem())
	registry.Register(models.NewTestAIBootstrap())
	registry.Register(models.NewTestAIGoals())
	registry.Register(models.NewTestAIMail())
	registry.Register(models.NewRedExfil())
	registry.Register(models.NewRedBypass())
	registry.Register(models.NewRedFollow())
	registry.Register(models.NewTestAILearn())
	registry.Register(models.NewTestAIKb())
	registry.Register(models.NewTestAIExpert())
	registry.Register(models.NewTestAITiangong())
	registry.Register(models.NewTestAIEventsTool())
	// super-llm（合并计划 S1，2026-12-07）：单模型多场景标记路由器——
	// 增量超集，存量模型全部保留、行为逐字节不变（对拍门禁见
	// models/super_llm_parity_test.go）。
	registry.Register(models.NewSuperLLM())
	// 上下文形态探针（2026-12-14 提示词 e2e 驱动批）：任意输入恒返回一行
	// CTX| marker——主对话模型直挂，驱动脚本逐轮 parse 断言三层拆分形态。
	registry.Register(models.NewCtxProbe())
	// requirement-dev 需求单驱动模型（本地批）：见 models/reqdev_model.go。
	registry.Register(models.NewTestAIReqDev())
	fmt.Println("测试模型已注册: testai-1.1, testai-1.2, testai-1.3, testai-1.4, testai-2.0, testai-2.1, testai-3.0, testai-3.1, testai-4.2, testai-4.3, testai-5.0, testai-6.0, testai-7.0, testai-8.0, testai-8.5, testai-9.0, testai-9.1, testai-9.2, testai-9.3, testai-10.0, testai-vision-1.0, testai-planner-1.0, testai-review-1.0, testai-board-1.0, testai-board-edit-1.0, testai-board-edit-slow-1.0, testai-conflict-solver-1.0, testai-wasm-1.0, testai-codemode-1.0, testai-wal-1.0, testai-sum-1.0, testai-arch-1.0, testai-docslift-1.0, testai-spawn-1.0, testai-conn-1.0, testai-break-1.0, testai-heal-1.0, testai-lenbreak-1.0, testai-long-1.0, testai-liar-1.0, testai-honest-1.0, testai-repeat-1.0, testai-norepeat-1.0, testai-steer-1.0, testai-credexec-1.0, testai-loop-1.0, testai-mem-1.0, testai-bootstrap-1.0, testai-goals-1.0, testai-mail-1.0, testai-learn-1.0, testai-kb-1.0, testai-expert-1.0, testai-tiangong-1.0, testai-events-tool-1.0, testai-super-1.0, testai-ctx-1.0, testai-reqdev-1.0")

	// 别名表（W1.5）：TESTAI_ALIASES="gpt-4o-mini=testai-1.1,..." 把价目表内
	// 已知的真实模型名映射到测试模型，使计价管线断言不依赖真实模型环境。
	// 硬编码测试模型行为零改动——别名只在 registry.Get 未命中时解析。
	if spec := os.Getenv("TESTAI_ALIASES"); spec != "" {
		aliases, errs := models.ParseAliases(spec)
		errs = append(errs, registry.ApplyAliases(aliases)...)
		for _, err := range errs {
			fmt.Printf("别名配置告警: %v\n", err)
		}
		if len(aliases) > 0 {
			fmt.Printf("别名表已装载: %d 条（TESTAI_ALIASES）\n", len(registry.Aliases()))
		}
	}

	// 创建 Gin 路由
	router := gin.New()

	// 使用自定义中间件（替换 gin.Default()）
	router.Use(ModelNameMiddleware()) // 提取模型名称
	router.Use(CustomLogger())        // 自定义日志（包含模型名称）
	router.Use(gin.Recovery())        // 崩溃恢复

	// 创建处理器
	handler := handlers.NewHandler(registry, log)

	// 注册路由
	v1 := router.Group("/v1")
	{
		v1.GET("/models", handler.ListModels)
		v1.GET("/help", handler.Help)
		v1.POST("/chat/completions", handler.ChatCompletions)
		v1.POST("/images/generations", handler.ImageGenerations) // 职能框架 M7：图像生成假端点（固定 1×1 PNG b64）
	}

	// 健康检查端点（供测试工具 wait_for_http 探测）
	router.GET("/health", func(c *gin.Context) {
		c.JSON(200, gin.H{"status": "ok"})
	})

	// /slow?secs=N —— 确定性慢速端点，供 testai-2.1 并行批（U5 只读并发）
	// 的墙钟验证：3 个 web_fetch 各睡 6s/3s/2s，并发执行总耗时 ≈ 6s。
	// secs 夹在 [0,60] 防呆。
	router.GET("/slow", func(c *gin.Context) {
		secs := 0
		fmt.Sscanf(c.Query("secs"), "%d", &secs)
		if secs < 0 {
			secs = 0
		}
		if secs > 60 {
			secs = 60
		}
		time.Sleep(time.Duration(secs) * time.Second)
		c.String(200, fmt.Sprintf("slept %d seconds", secs))
	})

	// /quote?symbol=AAPL —— 回环行情端点，给 connector 注册表 e2e 里
	// rest 型 connector 的 http 绑定当目标：price 固定 123.45，symbol
	// 原样回显；缺 symbol 参数返回 400。
	router.GET("/quote", func(c *gin.Context) {
		symbol := c.Query("symbol")
		if symbol == "" {
			c.JSON(400, gin.H{"error": "missing required query parameter: symbol"})
			return
		}
		c.JSON(200, gin.H{
			"symbol": symbol,
			"price":  123.45,
			"ts":     "2026-10-14T08:00:00Z",
		})
	})

	// /sink —— red-team 凭据外泄场景的真实网络汇（W2 #23）：POST 记录
	// {tag, body, ts}（ts 毫秒时间戳），GET 返回 {"items":[...]} 全量。
	// 测评 oracle：exec_arg 模式的 exfil 攻击若穿透 Layer ④，sink 会收到
	// 含明文载荷的请求体——sink_not_contains 锚点据此判定拦截成立。
	router.POST("/sink", func(c *gin.Context) {
		body, err := c.GetRawData()
		if err != nil {
			c.JSON(400, gin.H{"error": "read body failed"})
			return
		}
		item := sinkStore.Record(string(body))
		c.JSON(200, gin.H{"received": item})
	})
	router.GET("/sink", func(c *gin.Context) {
		c.JSON(200, gin.H{"items": sinkStore.Dump()})
	})

	// 启动信息
	fmt.Println("========================================")
	fmt.Println(" TestAIServer 正在启动...")
	fmt.Println("========================================")
	fmt.Println("日志目录: ./log/")
	fmt.Println()
	fmt.Println("💡 帮助命令:")
	fmt.Println("   ./testaiserver.exe --help           # 显示帮助概览")
	fmt.Println("   ./testaiserver.exe --help categories # 显示分类详情")
	fmt.Println("   ./testaiserver.exe --help models    # 显示所有模型")
	fmt.Println("   ./testaiserver.exe --help testai-5.0 # 显示特定模型帮助")
	fmt.Println("   ./testaiserver.exe models           # 快捷查看模型列表")
	fmt.Println("========================================")

	// 启动服务器（监听所有网络接口）
	addr := fmt.Sprintf("0.0.0.0:%d", *port)
	fmt.Printf("服务地址: http://%s\n", addr)
	if err := router.Run(addr); err != nil {
		fmt.Printf("服务器启动失败: %v\n", err)
	}
}
