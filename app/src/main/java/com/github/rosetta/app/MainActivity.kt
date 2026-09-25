/*
 * MainActivity.kt —— rosetta 演示与控制台(Compose)
 *
 * 两段:会话卡(busybox applet 快捷运行)、输出卡(guest stdio +
 * 退出码)。Shizuku 卡已随借壳模型删除(ADR-0019 决策 5:service
 * 组件壳天然免疫幻影进程杀手;ADR-0020 清尾)。
 */
package com.github.rosetta.app

import android.Manifest
import android.content.pm.PackageManager
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.core.content.ContextCompat
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp

class MainActivity : ComponentActivity() {

    private val vm: MainViewModel by viewModels()

    private val permReq = registerForActivityResult(
        ActivityResultContracts.RequestPermission()) { granted ->
        /* dangerous 权限(拍板 1):授予即绑 :gateway;拒绝 = UI 空转 */
        if (granted) vm.bindAdmin()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val perm = "com.github.rosetta.permission.ADMIN"
        if (ContextCompat.checkSelfPermission(this, perm) == PackageManager.PERMISSION_GRANTED) {
            vm.bindAdmin()
        } else {
            permReq.launch(perm)
        }
        setContent {
            MaterialTheme {
                Surface(Modifier.fillMaxSize()) { ShimScreen(vm) }
            }
        }
    }
}

@Composable
private fun ShimScreen(vm: MainViewModel) {
    val ui by vm.ui.collectAsState()
    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("rosetta 控制台", style = MaterialTheme.typography.headlineSmall)
        SessionCard(ui, vm)
        OutputCard(ui)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun SessionCard(ui: MainViewModel.UiState, vm: MainViewModel) {
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("会话(busybox 静态 musl,fake root)", style = MaterialTheme.typography.titleMedium)
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                val applets = listOf(
                    "uname" to listOf("uname", "-m"),
                    "id" to listOf("id"),
                    "echo" to listOf("echo", "hello from shim"),
                    "ls /etc" to listOf("ls", "/etc"),
                    "sh 嵌套" to listOf("sh", "-c", "echo nested && id"),
                )
                applets.forEach { (label, args) ->
                    AssistChip(
                        onClick = { vm.runApplet(args) },
                        label = { Text(label) },
                        enabled = !ui.running,
                    )
                }
            }
            if (ui.running) {
                LinearProgressIndicator(Modifier.fillMaxWidth())
            }
            ui.lastExit?.let {
                Text("退出码:$it", style = MaterialTheme.typography.bodyMedium)
            }
        }
    }
}

@Composable
private fun OutputCard(ui: MainViewModel.UiState) {
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp)) {
            Text("输出", style = MaterialTheme.typography.titleMedium)
            Spacer(Modifier.height(8.dp))
            SelectionContainer {
                Text(
                    ui.output.ifEmpty { "(空)" },
                    fontFamily = FontFamily.Monospace,
                    style = MaterialTheme.typography.bodySmall,
                )
            }
        }
    }
}
